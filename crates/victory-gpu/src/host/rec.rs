//! A host list's D3D12 list, with barrier calls joined
//! (`VICTORY_JOIN_BARRIERS=1`; off by default; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_JOIN_BARRIERS`).
//!
//! The state changes the host asks for (`crate::list::ensure_state`, the
//! aliasing before a texture's first upload) and the title's own barriers
//! wait here instead of going to the list at once; they go, in the order
//! they were asked for, in one call, at the next use of the list for
//! anything else. Every use goes through [`Rec`]'s `Deref`, so nothing is
//! recorded before a barrier asked for earlier. In a replay of capture
//! replay5 joining the calls that had no work between them saved 2.4 ms of
//! 79.5 (2,490 calls joined, 1,619 of them a texture's state change after
//! its upload followed by the next texture's aliasing).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether barriers are held now (`VICTORY_JOIN_BARRIERS=1`, or its phase
/// of `VICTORY_AB`).
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_BARRIERS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOIN_BARRIERS").is_some_and(|v| v == "1"))
}

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`), and the title's barriers name what
/// the title keeps alive until the list has run.
struct Held(Vec<D3D12_RESOURCE_BARRIER>);

// SAFETY: borrowed interface pointers of free-threaded objects.
unsafe impl Send for Held {}

/// Since the last frame-rate line: barrier calls asked for while held, and
/// calls made of them.
pub(crate) static STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) struct Rec {
    list: ID3D12GraphicsCommandList,
    /// The COM identity, cached only on recordings with shader timestamps.
    #[cfg(feature = "diagnostics")]
    pub(super) shader_times_id: std::sync::atomic::AtomicUsize,
    /// Its allocator, or its lease on a shared one (`super::alloc`).
    lane: super::alloc::Lane,
    any: AtomicBool,
    held: Mutex<Held>,
    /// With [`lazy_on`]: a title barrier (a global unordered-access barrier,
    /// `crate::list` `barrier_groups`) waits here for the first command that
    /// needs it; and whether anything was accessed, and written, since the
    /// last such barrier went to the list (both true at the start: unknown).
    global: AtomicBool,
    accessed: AtomicBool,
    written: AtomicBool,
}

/// Whether the title's barriers go to the list only when a command needs
/// them (`VICTORY_UAV_BARRIER_SKIP=1`).
///
/// Every title barrier call is a global unordered-access barrier
/// (`crate::list` `barrier_groups`): the host's state changes order
/// textures, so what the barrier gives is the order of shader accesses to
/// buffers, which the host does not track by state. Run 2026-11-29 22:04: the
/// card works ~93 ms a frame and the title asks for ~800 of them; each makes
/// the card finish all work before it.
///
/// Held, a barrier goes to the list before the first command that needs it:
/// one that may write (a dispatch, a draw whose shaders can store or with
/// unordered views, anything not known) if anything was accessed since the
/// last barrier that went (a write after a read or a write); one that only
/// reads ([`Rec::reading`]) if something was written since (a read after a
/// write). One that may write with nothing accessed since makes the held
/// barrier unneeded: nothing before it is left to order. A list begins
/// unknown (lists of one submission may overlap on the card), a held barrier
/// goes before any other barrier, and at the list's close.
pub(crate) fn lazy_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UAV_BARRIER_SKIP").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line: title barriers asked for, made, and found
/// unneeded ([`lazy_on`]).
pub(crate) static LAZY: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Why a held title barrier went to the list.
#[derive(Clone, Copy)]
enum Emit {
    Deref,
    Dispatch,
    Reading,
    Barrier,
    Finish,
}

#[cfg(feature = "diagnostics")]
static EMITTED: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What a held title barrier does before a command ([`lazy_on`]).
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// It goes to the list now.
    Emit,
    /// It is not needed: nothing since the last barrier is left to order.
    Drop,
    /// It waits for a later command.
    Keep,
}

/// [`Step`] for a command that may write (`write`) or only reads, with
/// something `accessed` and `written` since the last barrier that went.
fn held_barrier(accessed: bool, written: bool, write: bool) -> Step {
    match (write, accessed, written) {
        // A write after a read or a write; a read after a write.
        (true, true, _) | (false, _, true) => Step::Emit,
        // A write with nothing before it since the last barrier.
        (true, false, _) => Step::Drop,
        // A read after reads: a later write may still need it.
        (false, _, false) => Step::Keep,
    }
}

/// A global unordered-access barrier.
fn global_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

impl Rec {
    pub(crate) fn new(list: ID3D12GraphicsCommandList, lane: super::alloc::Lane) -> Self {
        Self {
            list,
            lane,
            #[cfg(feature = "diagnostics")]
            shader_times_id: std::sync::atomic::AtomicUsize::new(0),
            any: AtomicBool::new(false),
            held: Mutex::new(Held(Vec::new())),
            global: AtomicBool::new(false),
            accessed: AtomicBool::new(true),
            written: AtomicBool::new(true),
        }
    }

    /// A title barrier ([`lazy_on`]): held until a command needs it, or
    /// recorded now.
    ///
    /// # Safety
    /// An open list.
    pub(crate) unsafe fn title_barrier(&self) {
        LAZY[0].fetch_add(1, Relaxed);
        if lazy_on() {
            self.global.store(true, Relaxed);
            return;
        }
        LAZY[1].fetch_add(1, Relaxed);
        // SAFETY: the caller's; no resource named.
        unsafe { self.barriers(&[global_barrier()]) };
    }

    /// The held title barrier goes to the list (where barriers go), and
    /// what was accessed before it is ordered.
    fn emit_global(&self, _why: Emit) {
        if !self.global.swap(false, Relaxed) {
            return;
        }
        LAZY[1].fetch_add(1, Relaxed);
        #[cfg(feature = "diagnostics")]
        if super::spans::on() {
            EMITTED[_why as usize].fetch_add(1, Relaxed);
        }
        self.accessed.store(false, Relaxed);
        self.written.store(false, Relaxed);
        // SAFETY: an open list (a held barrier was asked for on it); no
        // resource named.
        unsafe { self.barriers_now(&[global_barrier()]) };
    }

    /// A command that may write (`write`) or only reads is about to go to
    /// the list: the held barrier first if it needs one ([`lazy_on`]).
    fn command(&self, write: bool, why: Emit) {
        if !lazy_on() {
            return;
        }
        if self.global.load(Relaxed) {
            match held_barrier(self.accessed.load(Relaxed), self.written.load(Relaxed), write) {
                Step::Emit => self.emit_global(why),
                Step::Drop => {
                    self.global.store(false, Relaxed);
                    LAZY[2].fetch_add(1, Relaxed);
                }
                Step::Keep => {}
            }
        }
        self.accessed.store(true, Relaxed);
        if write {
            self.written.store(true, Relaxed);
        }
    }

    /// The list, for a command that only reads what shaders access (a draw
    /// whose shaders store nothing and have no unordered views).
    pub(crate) fn reading(&self) -> &ID3D12GraphicsCommandList {
        self.command(false, Emit::Reading);
        self.ready()
    }

    /// A title dispatch may write, just like a use through Deref.
    pub(crate) fn dispatching(&self) -> &ID3D12GraphicsCommandList {
        self.command(true, Emit::Dispatch);
        self.ready()
    }

    /// The list, for a command that accesses nothing shaders touch (state:
    /// the pipeline, root arguments, tables, vertex and index buffers,
    /// viewports, targets).
    pub(crate) fn quiet(&self) -> &ID3D12GraphicsCommandList {
        self.ready()
    }

    /// Before the list is closed: a barrier still held goes to it.
    pub(crate) fn finish(&self) {
        self.emit_global(Emit::Finish);
    }

    /// The title commands have all been recorded and the list is about to
    /// close. Use the underlying list without asking the barrier recorder
    /// to classify the timestamp resolve as a title access.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn resolve_shader_times(&self) {
        let id = self.shader_times_id.load(Relaxed);
        if id != 0 {
            super::shader_times::closing(id, &self.list);
        }
    }

    #[cfg(feature = "diagnostics")]
    fn discard_shader_times(&self) {
        let id = self.shader_times_id.swap(0, Relaxed);
        if id != 0 {
            super::shader_times::discard(id);
        }
    }

    /// The list, with what is held recorded first.
    fn ready(&self) -> &ID3D12GraphicsCommandList {
        if self.any.load(Relaxed) {
            self.flush();
        }
        self.open()
    }

    /// The list, opened on a shared allocator if it was reset since its
    /// last use.
    #[inline]
    fn open(&self) -> &ID3D12GraphicsCommandList {
        if self.lane.fresh()
            && let Err(e) = self.lane.begin(&self.list)
        {
            super::fail(format_args!("a host command list did not open on a shared allocator ({e})"));
        }
        &self.list
    }

    /// The list was closed (`HostList::close`).
    pub(crate) fn closed(&self) {
        self.lane.closed();
    }

    /// Lets the list's recording go: with its own allocator, both are reset
    /// and the list is open again; on a shared one it opens at its next
    /// use.
    ///
    /// # Safety
    /// No submission of the list may still run.
    pub(crate) unsafe fn reset(&self) -> windows::core::Result<()> {
        // What was held belonged to the recording let go.
        self.held.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
        self.any.store(false, Relaxed);
        // A new recording begins unknown.
        self.global.store(false, Relaxed);
        self.accessed.store(true, Relaxed);
        self.written.store(true, Relaxed);
        // SAFETY: the caller's.
        unsafe { self.lane.reset(&self.list) }?;
        #[cfg(feature = "diagnostics")]
        super::spans::discard(&self.list);
        #[cfg(feature = "diagnostics")]
        self.discard_shader_times();
        Ok(())
    }

    /// Records `barriers` now, or holds them for the next use of the list.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if barriers.is_empty() {
            return;
        }
        // A held title barrier keeps its place in front of these.
        self.emit_global(Emit::Barrier);
        // SAFETY: the caller's.
        unsafe { self.barriers_now(barriers) }
    }

    /// [`Rec::barriers`] behind any held title barrier.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    unsafe fn barriers_now(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if !on() {
            // (What was held while it was on goes first.)
            if self.any.load(Relaxed) {
                self.flush();
            }
            // SAFETY: the caller's.
            unsafe { self.open().ResourceBarrier(barriers) };
            return;
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        // A resource whose state changes again: what is held goes first, so
        // that no call holds two changes of one resource.
        if barriers.iter().filter_map(named).any(|r| held.0.iter().filter_map(named).any(|h| h == r)) {
            // SAFETY: as in `flush`.
            unsafe { self.open().ResourceBarrier(&held.0) };
            held.0.clear();
            STATS[1].fetch_add(1, Relaxed);
        }
        // SAFETY: a plain copy of the descriptions; nothing is released
        // through them (their pointers are borrowed, `ManuallyDrop`).
        held.0.extend(barriers.iter().map(|b| unsafe { std::ptr::read(b) }));
        STATS[0].fetch_add(1, Relaxed);
        self.any.store(true, Relaxed);
    }

    /// What is held goes to the list, in one call.
    fn flush(&self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Relaxed);
        if held.0.is_empty() {
            return;
        }
        // SAFETY: the barriers were asked for on this open list, in order;
        // their resources are alive (`Held`).
        unsafe { self.open().ResourceBarrier(&held.0) };
        held.0.clear();
        STATS[1].fetch_add(1, Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Rec {
    fn drop(&mut self) {
        super::spans::discard(&self.list);
        self.discard_shader_times();
    }
}

/// The resource a state change or aliasing names (its interface pointer).
fn named(b: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
    // SAFETY: the union's member is the one `Type` says; a pointer read.
    unsafe {
        let p: Option<&ID3D12Resource> = match b.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => b.Anonymous.Transition.pResource.as_ref(),
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => b.Anonymous.Aliasing.pResourceAfter.as_ref(),
            _ => None,
        };
        p.map(|r| windows::core::Interface::as_raw(r) as usize)
    }
}

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first. Any use not known to be
    /// harmless counts as one that may write ([`lazy_on`]).
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        self.command(true, Emit::Deref);
        self.ready()
    }
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [asked, made] = [0, 1].map(|i| STATS[i].swap(0, Relaxed) as f64 / frames);
    if asked > 0.0 {
        tracing::info!(
            "barrier calls per frame (VICTORY_JOIN_BARRIERS): {asked:.0} asked for, {made:.0} made of them"
        );
    }
    let [title, made, unneeded] = [0, 1, 2].map(|i| LAZY[i].swap(0, Relaxed) as f64 / frames);
    #[cfg(feature = "diagnostics")]
    if super::spans::on() {
        let [deref, dispatch, reading, barrier, finish] = EMITTED.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
        if title > 0.0 || deref + dispatch + reading + barrier + finish > 0.0 {
            tracing::info!(
                "title barriers per frame (VICTORY_UAV_BARRIER_SKIP: {}): {title:.0} asked for, {made:.0} made, \
                 {unneeded:.0} found unneeded (nothing accessed since the last one before a write); held ones emitted by \
                 Deref {deref:.0}, dispatch {dispatch:.0}, reading after a write {reading:.0}, another barrier {barrier:.0}, finish {finish:.0}",
                lazy_on()
            );
        }
        return;
    }
    if title > 0.0 {
        tracing::info!(
            "title barriers per frame (VICTORY_UAV_BARRIER_SKIP: {}): {title:.0} asked for, {made:.0} made, \
             {unneeded:.0} found unneeded (nothing accessed since the last one before a write)",
            lazy_on()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Step, held_barrier};

    #[test]
    fn a_held_barrier_goes_before_the_first_command_that_needs_it() {
        // A list begins unknown (accessed and written): the first command,
        // read or write, has the barrier.
        assert_eq!(held_barrier(true, true, false), Step::Emit);
        assert_eq!(held_barrier(true, true, true), Step::Emit);
        // Reads after the last barrier, then a write: write after read.
        assert_eq!(held_barrier(true, false, true), Step::Emit);
        // Reads after reads: kept for a later write.
        assert_eq!(held_barrier(true, false, false), Step::Keep);
        assert_eq!(held_barrier(false, false, false), Step::Keep);
        // A write with nothing accessed since the last barrier: nothing to order.
        assert_eq!(held_barrier(false, false, true), Step::Drop);
    }
}
