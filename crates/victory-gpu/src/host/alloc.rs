//! Command allocators shared by host lists (`VICTORY_SHARED_ALLOCATORS=1`;
//! off by default).
//!
//! Each host list had an allocator of its own, and its prelude another.
//! On this PC's driver (RTX 4070 Laptop, `tests/allocator_cost.rs`) an
//! allocator with its list costs about 500 KB of private memory however
//! little is recorded into it, and a list that shares an allocator 25 KB.
//! About 1,200 host lists are alive in a street, most with a prelude: some
//! 0.9 GB that the shared allocators bring down to tens of MB.
//!
//! The Direct3D rules they keep:
//! - only one list is open on an allocator at a time: a slab is handed to a
//!   list that opens and is free for the next one when that list closes;
//! - an allocator is reset only when no list recorded into it can still
//!   run: each list holds its slab ([`Lease`]) until its own reset, which
//!   comes after its last submission was waited for (as the reset of its
//!   own allocator did), and the slab is reset when no lease is left.
//!
//! A slab takes [`CAP`] openings and then no more until it is reset, so
//! that one list that keeps its recording for long (a title list submitted
//! again and again) holds back only that many lists' memory.
//!
//! A list opens lazily: its reset lets its recording go and leaves it
//! closed ([`Lane::reset`]); the first use of it after that opens it on a
//! slab ([`Lane::begin`]). With the switch off a lane is the list's own
//! allocator, reset and reopened at once, as before.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

/// Openings a slab takes before it waits to be reset ([`cap`]).
const CAP: usize = 32;

/// Openings a slab takes before it waits to be reset: [`CAP`], or
/// `VICTORY_SHARED_ALLOCATOR_LISTS=<n>` (1 to 32; the launcher's low-memory
/// settings: 8).
///
/// Each opening holds driver memory until its slab is reset, whatever it
/// records: on an RTX 4070 Laptop's driver 207 KB of write-combined memory
/// counted in the card's use of the PC's memory (NON_LOCAL), and that pool
/// keeps its highest size for the rest of the run, after resets and after
/// the allocators are let go (`tests/allocator_wc.rs`, 2026-11-29). A slab
/// is reset only when every list recorded into it was, so one list kept long
/// (a title's list submitted again and again) holds all its slab's openings:
/// 32 of them, 6.6 MB, where 8 hold 1.7 MB.
fn cap() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_SHARED_ALLOCATOR_LISTS")
            .ok()
            .and_then(|v| v.trim().parse::<i64>().ok())
            .map_or(CAP, |n| n.clamp(1, CAP as i64) as usize)
    })
}

/// For the memory line: the lists' recordings in the slabs now (openings
/// since each slab's last reset), each of which holds driver memory.
#[cfg(feature = "diagnostics")]
pub(crate) fn openings() -> usize {
    POOL.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| s.opened.load(Relaxed)).sum()
}

/// Whether host lists share allocators (`VICTORY_SHARED_ALLOCATORS=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHARED_ALLOCATORS").is_some_and(|v| v == "1"))
}

/// Slabs alive and slabs reset since the start, for the memory line.
pub(crate) static SLABS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

struct Slab {
    allocator: ID3D12CommandAllocator,
    /// Lists whose recording lies in the allocator (the open one too).
    live: AtomicUsize,
    /// Openings since the allocator was last reset.
    opened: AtomicUsize,
    /// A list is open on it.
    open: AtomicBool,
}

impl Drop for Slab {
    fn drop(&mut self) {
        SLABS[0].fetch_sub(1, Relaxed);
    }
}

/// Every slab. Taking and letting go of one hold this lock, so a slab
/// found with no lease left has none while it is reset.
static POOL: Mutex<Vec<Arc<Slab>>> = Mutex::new(Vec::new());

/// A list's hold on a slab: its recording lies there.
pub(crate) struct Lease {
    slab: Arc<Slab>,
    open: bool,
}

impl Lease {
    pub(crate) fn allocator(&self) -> &ID3D12CommandAllocator {
        &self.slab.allocator
    }

    /// The list on it was closed: another list may open on the slab.
    fn closed(&mut self) {
        if std::mem::take(&mut self.open) {
            self.slab.open.store(false, Relaxed);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if self.open {
            self.slab.open.store(false, Relaxed);
        }
        if self.slab.live.fetch_sub(1, Relaxed) == 1 && !self.slab.open.load(Relaxed) {
            // No list recorded into it can run any more (each let go of its
            // lease after its last submission was waited for, or never
            // submitted): what it holds is free for the next lists.
            // SAFETY: as said; no list is open on it.
            if unsafe { self.slab.allocator.Reset() }.is_ok() {
                self.slab.opened.store(0, Relaxed);
                SLABS[1].fetch_add(1, Relaxed);
            } else {
                // Left full: it takes no more openings and goes when the
                // pool is next pruned.
                self.slab.opened.store(cap(), Relaxed);
            }
        }
        drop(pool);
    }
}

/// A slab for a list that opens now: one with no open list and room, or a
/// new one.
fn take(device: &ID3D12Device) -> windows::core::Result<Lease> {
    let cap = cap();
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let found = pool.iter().find(|s| !s.open.load(Relaxed) && s.opened.load(Relaxed) < cap).cloned();
    let slab = match found {
        Some(slab) => slab,
        None => {
            // Slabs nobody holds and that are full were not reset (a failed
            // reset): let them go before adding one.
            pool.retain(|s| Arc::strong_count(s) > 1 || s.live.load(Relaxed) > 0 || s.opened.load(Relaxed) < cap);
            // SAFETY: plain object creation.
            let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
            SLABS[0].fetch_add(1, Relaxed);
            let slab = Arc::new(Slab {
                allocator,
                live: AtomicUsize::new(0),
                opened: AtomicUsize::new(0),
                open: AtomicBool::new(false),
            });
            pool.push(slab.clone());
            slab
        }
    };
    slab.open.store(true, Relaxed);
    slab.opened.fetch_add(1, Relaxed);
    slab.live.fetch_add(1, Relaxed);
    Ok(Lease { slab, open: true })
}

const OPEN: u8 = 0;
const CLOSED: u8 = 1;
/// Reset: nothing recorded is kept; opened at its next use.
const FRESH: u8 = 2;

/// Where a host list's (or a prelude's) commands go: its own allocator, or
/// a lease on a shared one.
pub(crate) struct Lane {
    own: Option<ID3D12CommandAllocator>,
    /// For slabs made when the list opens again.
    device: ID3D12Device,
    lease: Mutex<Option<Lease>>,
    state: AtomicU8,
}

impl Lane {
    /// A lane for a list made now, and the allocator to make it with (it
    /// is made open).
    pub(crate) fn new(device: &ID3D12Device) -> windows::core::Result<(Self, ID3D12CommandAllocator)> {
        Self::with(device, on())
    }

    fn with(device: &ID3D12Device, shared: bool) -> windows::core::Result<(Self, ID3D12CommandAllocator)> {
        if shared {
            let lease = take(device)?;
            let allocator = lease.allocator().clone();
            let lane = Self { own: None, device: device.clone(), lease: Mutex::new(Some(lease)), state: AtomicU8::new(OPEN) };
            Ok((lane, allocator))
        } else {
            // SAFETY: plain object creation.
            let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)? };
            let lane =
                Self { own: Some(allocator.clone()), device: device.clone(), lease: Mutex::new(None), state: AtomicU8::new(OPEN) };
            Ok((lane, allocator))
        }
    }

    /// Whether the list waits to be opened ([`Lane::begin`]).
    #[inline]
    pub(crate) fn fresh(&self) -> bool {
        self.state.load(Relaxed) == FRESH
    }

    /// Opens a list that was reset, on a slab. Nothing for a list that is
    /// open or closed.
    pub(crate) fn begin(&self, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        let mut lease = self.lease.lock().unwrap_or_else(|e| e.into_inner());
        if self.state.load(Relaxed) != FRESH {
            return Ok(());
        }
        let taken = take(&self.device)?;
        // SAFETY: the list is closed and its old recording was let go; no
        // other list is open on the slab.
        unsafe { list.Reset(taken.allocator(), None)? };
        *lease = Some(taken);
        self.state.store(OPEN, Relaxed);
        Ok(())
    }

    /// The list was closed.
    pub(crate) fn closed(&self) {
        if let Some(lease) = self.lease.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            lease.closed();
        }
        self.state.store(CLOSED, Relaxed);
    }

    /// The list's recording is no longer needed (its submissions ran). With
    /// its own allocator it is reset and reopened at once; on a slab it is
    /// let go and the list opens at its next use.
    ///
    /// # Safety
    /// No submission of the list may still run; the list is closed.
    pub(crate) unsafe fn reset(&self, list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
        if let Some(allocator) = &self.own {
            // SAFETY: the caller's.
            unsafe {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
            }
            self.state.store(OPEN, Relaxed);
            return Ok(());
        }
        let gone = self.lease.lock().unwrap_or_else(|e| e.into_inner()).take();
        // A list opened and never closed (used for nothing since its last
        // reset) is closed first: it opens on a slab again with `Reset`,
        // which takes a closed list.
        if self.state.swap(FRESH, Relaxed) == OPEN {
            // SAFETY: the caller's; an open list of ours.
            let _ = unsafe { list.Close() };
        }
        drop(gone);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
    use windows::core::Interface;

    /// A device with the debug layer when the PC has it (its errors are
    /// read back), the default adapter.
    fn device() -> Option<(ID3D12Device, Option<ID3D12InfoQueue>)> {
        // SAFETY: plain device creation.
        unsafe {
            let mut debug: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut debug).is_ok()
                && let Some(debug) = &debug
            {
                debug.EnableDebugLayer();
            }
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            let device = device?;
            let info = device.cast::<ID3D12InfoQueue>().ok();
            Some((device, info))
        }
    }

    fn errors(info: &Option<ID3D12InfoQueue>) -> Vec<String> {
        let Some(info) = info else { return Vec::new() };
        let mut out = Vec::new();
        // SAFETY: the info queue's own messages, sized by its first call.
        unsafe {
            for i in 0..info.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = info.GetMessage(i, None, &mut len);
                let mut bytes = vec![0u8; len];
                let message = bytes.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if info.GetMessage(i, Some(message), &mut len).is_ok()
                    && (*message).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0
                {
                    let text = std::ffi::CStr::from_ptr((*message).pDescription.cast());
                    out.push(text.to_string_lossy().into_owned());
                }
            }
            info.ClearStoredMessages();
        }
        out
    }

    fn uav_barrier(list: &ID3D12GraphicsCommandList) {
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        };
        // SAFETY: an open list; a UAV barrier on no resource is legal.
        unsafe { list.ResourceBarrier(std::slice::from_ref(&barrier)) };
    }

    /// Hundreds of lists on shared allocators, recorded, run, waited for,
    /// reset and recorded again, as host lists are: no Direct3D error, and
    /// slabs in the tens, not one per list.
    #[test]
    fn shared_lanes_record_run_and_reset() {
        let Some((device, info)) = device() else {
            eprintln!("no Direct3D 12 device: skipped");
            return;
        };
        eprintln!("debug layer: {}", if info.is_some() { "on, errors are checked" } else { "not installed" });
        const LISTS: usize = 300;
        // SAFETY: plain object creation and use; each list is run and
        // waited for before its reset.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            let mut value = 0u64;
            let mut wait = |queue: &ID3D12CommandQueue| {
                value += 1;
                queue.Signal(&fence, value).unwrap();
                fence.SetEventOnCompletion(value, event).unwrap();
                WaitForSingleObject(event, INFINITE);
            };
            let alive_before = SLABS[0].load(Relaxed);
            let mut lists = Vec::new();
            for _ in 0..LISTS {
                let (lane, allocator) = Lane::with(&device, true).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                uav_barrier(&list);
                list.Close().unwrap();
                lane.closed();
                lists.push((lane, list));
            }
            for round in 0..4 {
                let run: Vec<Option<ID3D12CommandList>> = lists.iter().map(|(_, l)| Some(l.cast().unwrap())).collect();
                queue.ExecuteCommandLists(&run);
                wait(&queue);
                for (lane, list) in &lists {
                    lane.reset(list).unwrap();
                    assert!(lane.fresh());
                }
                // Some lists are reset and left unused for a round, as idle
                // host lists are.
                for (i, (lane, list)) in lists.iter().enumerate() {
                    if (i + round) % 5 == 0 {
                        continue;
                    }
                    lane.begin(list).unwrap();
                    for _ in 0..(i % 7) {
                        uav_barrier(list);
                    }
                    list.Close().unwrap();
                    lane.closed();
                }
                lists.retain(|(lane, _)| !lane.fresh());
            }
            let alive = SLABS[0].load(Relaxed) - alive_before;
            eprintln!("{LISTS} lists, 4 rounds: {alive} shared allocators, {} resets", SLABS[1].load(Relaxed));
            let errors = errors(&info);
            assert!(errors.is_empty(), "Direct3D errors: {errors:#?}");
            assert!(alive <= LISTS.div_ceil(cap()) * 3, "{alive} slabs for {LISTS} lists");
            drop(lists);
        }
    }
}
