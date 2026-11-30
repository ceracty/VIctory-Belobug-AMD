//! Diagnostics: how long the card itself works on our submissions, by its own
//! timestamps (`VICTORY_CARD_SPANS=1`). The clock of the frame line
//! (`card_clock_line`) counts from the call that sends a submission to the
//! moment a thread of ours wakes behind its last signal: the time the system
//! takes to hand a submission to the card and to report it done is in it, 40
//! times a frame. Here two lists made once, of nothing but a timestamp, stand
//! around each submission.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{IUnknown, Interface};

use super::Host;

/// Submissions stamped before the first stamps are read and used again.
const SPANS: usize = 512;

/// The stamps of one queue's submissions.
pub(super) struct Spans {
    _allocator: ID3D12CommandAllocator,
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    /// The mapped results, two a submission.
    data: usize,
    lists: Vec<ID3D12CommandList>,
    ticks_per_ms: f64,
    next: usize,
    sums: Sums,
    queues: [TitleQueue; SPANS],
    by_queue: [(u64, u64); 5],
}

/// The title lists between a pair of stamps (2026-11-30).
#[derive(Clone, Copy, PartialEq)]
enum TitleQueue {
    Graphics,
    Compute,
    Copy,
    Mixed,
    Ours,
}

impl TitleQueue {
    /// Empty parts left by detaching lists do not contribute a queue kind.
    fn of(parts: &[usize], kinds: &[u32], runs: usize) -> Self {
        let ends = parts.iter().copied().chain([runs]);
        let mut first = 0;
        let mut title = None;
        for (&kind, end) in kinds.iter().zip(ends) {
            if end > first {
                if title.is_some_and(|previous| previous != kind) {
                    return Self::Mixed;
                }
                title = Some(kind);
            }
            first = end;
        }
        match title {
            Some(0) => Self::Graphics,
            Some(2) => Self::Compute,
            Some(3) => Self::Copy,
            Some(_) => Self::Mixed,
            None => Self::Ours,
        }
    }
}

// SAFETY: free-threaded objects and a mapping only read behind a lock.
unsafe impl Send for Spans {}

/// What the stamps read so far add up to.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Sums {
    /// Submissions, ticks the card worked on them, ticks between them.
    count: u64,
    busy: u64,
    between: u64,
    /// Ticks of the longest one, and the last one's end.
    longest: u64,
    last: u64,
}

impl Sums {
    /// A submission that ran from `start` to `end` (card ticks), after those
    /// before it. The start's stamp may be of before the last one's end: the
    /// part before that end is the last one's.
    fn add(&mut self, start: u64, end: u64) {
        if start == 0 || end < start {
            return;
        }
        let start = start.max(self.last);
        let took = end.saturating_sub(start);
        if self.last != 0 {
            self.between += start - self.last;
        }
        self.count += 1;
        self.busy += took;
        self.longest = self.longest.max(took);
        self.last = end.max(self.last);
    }
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_SPANS").is_some_and(|v| v == "1"))
}

/// Whether our own passes are stamped too ([`Pass`], `VICTORY_PASS_TIMES=1`
/// with `VICTORY_CARD_SPANS=1`). Apart from the stamps around submissions:
/// a pair in the list around each pass, ~300 a frame. Run 2026-11-29 23:30
/// measured them (~6.5 ms of ~70) and felt slower to play; once measured,
/// they stay off.
pub(crate) fn pass_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var_os("VICTORY_PASS_TIMES").is_some_and(|v| v == "1"))
}

static SPANS_MADE: Mutex<Option<Option<Spans>>> = Mutex::new(None);

impl Host {
    /// The lists that go in front of and behind a submission about to be
    /// sent to the drawing queue, if stamps are asked for.
    pub(super) fn span_lists(&self, parts: &[usize], kinds: &[u32], runs: usize) -> Option<[ID3D12CommandList; 2]> {
        if !on() {
            return None;
        }
        let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
        let spans = made
            .get_or_insert_with(|| {
                self.make_spans()
                    .inspect_err(|e| tracing::warn!(error = %e, "no stamps around submissions"))
                    .ok()
            })
            .as_mut()?;
        let i = spans.next;
        spans.next = (i + 1) % SPANS;
        // The stamps of the submission that had these lists, that many
        // submissions ago: long done.
        // SAFETY: inside the mapping; written by the card at whole words.
        let (start, end) = unsafe {
            let at = (spans.data as *mut u64).add(2 * i);
            let read = (at.read_volatile(), at.add(1).read_volatile());
            at.write_volatile(0);
            at.add(1).write_volatile(0);
            read
        };
        let before = spans.sums;
        spans.sums.add(start, end);
        let (ticks, count) = &mut spans.by_queue[spans.queues[i] as usize];
        *ticks += spans.sums.busy - before.busy;
        *count += spans.sums.count - before.count;
        spans.queues[i] = TitleQueue::of(parts, kinds, runs);
        Some([spans.lists[2 * i].clone(), spans.lists[2 * i + 1].clone()])
    }

    fn make_spans(&self) -> windows::core::Result<Spans> {
        let device = &self.device;
        // SAFETY: plain object creation; lists of one allocator recorded one
        // after the other.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 2 * SPANS as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = self.read_back_buffer(16 * SPANS as u64).ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            std::ptr::write_bytes(data.cast::<u8>(), 0, 16 * SPANS);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let mut lists = Vec::with_capacity(2 * SPANS);
            for i in 0..2 * SPANS as u32 {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i);
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i, 1, &back, u64::from(i) * 8);
                list.Close()?;
                lists.push(list.cast()?);
            }
            Ok(Spans {
                _allocator: allocator,
                _heap: heap,
                _back: back,
                data: data as usize,
                lists,
                ticks_per_ms: self.queue.GetTimestampFrequency()? as f64 / 1000.0,
                next: 0,
                sums: Sums::default(),
                queues: [TitleQueue::Ours; SPANS],
                by_queue: [(0, 0); 5],
            })
        }
    }
}

static QUEUE_WAITS: Mutex<(u64, u64)> = Mutex::new((0, 0));

/// A title queue Wait whose value was still ahead on entry, and whether
/// it was put in the queue's line to hold later work (2026-11-30).
pub(crate) fn queue_wait(unmet: bool, queued: bool) {
    if unmet && on() {
        let mut waits = QUEUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
        waits.0 += 1;
        waits.1 += u64::from(queued);
    }
}

/// The title queue totals over the same frames as the FPS log (2026-11-30).
pub(super) fn queue_line(frames: f64) -> String {
    if !on() {
        return String::new();
    }
    let mut line = {
        let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
        made.as_mut().and_then(Option::as_mut).map_or_else(String::new, |spans| {
            let [(graphics, ng), (compute, nc), (copy, np), (mixed, nm), (ours, _)] =
                std::mem::take(&mut spans.by_queue)
                    .map(|(ticks, count)| (ticks as f64 / spans.ticks_per_ms / frames, count as f64 / frames));
            format!(
                "; the card's own stamps by title queue per frame: graphics {graphics:.1} ms in {ng:.1} submissions, \
                 compute {compute:.1} ms in {nc:.1}, copy {copy:.1} ms in {np:.1}, \
                 mixed {mixed:.1} ms in {nm:.1} (several kinds in one submission), ours only {ours:.1} ms"
            )
        })
    };
    let (unmet, held) = std::mem::take(&mut *QUEUE_WAITS.lock().unwrap_or_else(|e| e.into_inner()));
    use std::fmt::Write;
    let _ = write!(
        line,
        "; cross-queue waits not already met per frame: {:.1}, of them held {:.1}",
        unmet as f64 / frames,
        held as f64 / frames
    );
    line
}

/// The GPU timestamps the title was given since the last frame-rate line:
/// how many, how often a later one was 1 ms or more after the one before
/// (written with another submission), and where the first few lie.
static STAMPED: Mutex<(u64, u64, u64, Vec<usize>)> = Mutex::new((0, 0, 0, Vec::new()));

/// The title's GPU timestamp at `at` was given the value `now` (ticks of 10
/// ns).
pub(crate) fn stamped(at: usize, now: u64) {
    if !on() {
        return;
    }
    let mut s = STAMPED.lock().unwrap_or_else(|e| e.into_inner());
    s.0 += 1;
    s.1 += u64::from(now.saturating_sub(s.2) > 100_000);
    s.2 = now;
    if s.3.len() < 64 && !s.3.contains(&at) {
        s.3.push(at);
        tracing::info!(address = format_args!("{at:#x}"), now, "a GPU timestamp of the title");
    }
}

/// The viewports' sizes seen (each said once): whether the title draws its
/// scene at sizes of its choice.
pub(crate) fn viewport(width: u32, height: u32) {
    if !on() || width < 1024 || height < 576 {
        return;
    }
    static SEEN: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 200 && !seen.contains(&(width, height)) {
        seen.push((width, height));
        tracing::info!(width, height, "a viewport of the title");
    }
}

/// For the frame-rate line: what the stamps read since the last one say, per
/// frame (they are of some [`SPANS`] submissions ago).
pub(super) fn line(frames: f64) -> Option<f64> {
    {
        let mut s = STAMPED.lock().unwrap_or_else(|e| e.into_inner());
        if s.0 > 0 {
            tracing::info!(
                "GPU timestamps the title asked for per frame: {:.1}, in {:.1} groups written at one time",
                s.0 as f64 / frames,
                s.1 as f64 / frames
            );
        }
        (s.0, s.1) = (0, 0);
    }
    let working = {
        let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
        made.as_mut().and_then(Option::as_mut).and_then(|spans| submission_line(spans, frames))
    };
    if pass_on() {
        pass_line(frames);
    }
    working
}

fn submission_line(spans: &mut Spans, frames: f64) -> Option<f64> {
    let last = spans.sums.last;
    let s = std::mem::replace(&mut spans.sums, Sums { last, ..Sums::default() });
    let ms = |ticks: u64| ticks as f64 / spans.ticks_per_ms / frames;
    tracing::info!(
        "the card's own stamps per frame: {:.1} submissions, working {:.1} ms, idle between them {:.1} ms, the longest {:.1} ms",
        s.count as f64 / frames,
        ms(s.busy),
        ms(s.between),
        s.longest as f64 / spans.ticks_per_ms
    );
    (s.count != 0).then(|| ms(s.busy))
}

/// The translator's passes on the drawing queue, in the order shown on
/// the frame-rate line.
#[derive(Clone, Copy)]
pub(crate) enum Work {
    Clamp,
    HashCompare,
    CardSteps,
    Copy,
}

const PAIRS: u32 = 16384;
/// Let several frames of submissions pass before reading a result. The
/// signal on its own queue must also have completed, regardless of its age.
const PASS_AGE: u64 = 128;

struct Passes {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    data: usize,
    ticks_per_ms: f64,
    free: VecDeque<u32>,
    lists: HashMap<usize, Recording>,
    retired: Vec<Recording>,
    serial: u64,
    sums: [(u64, u64); 4],
    missed: u64,
}

#[derive(Default)]
struct Recording {
    pairs: Vec<(u32, Work)>,
    /// A list can be sent again without being recorded anew. Its queries
    /// then overwrite the same slots, so only the latest unread run counts.
    sent: Option<(ID3D12Fence, u64, u64)>,
}

static PASSES: Mutex<Option<Option<Passes>>> = Mutex::new(None);

/// A recording is seen through the graphics interface when stamped and
/// the command-list interface when submitted. Use its COM identity.
pub(super) fn list_key(list: &impl Interface) -> Option<usize> {
    list.cast::<IUnknown>().ok().map(|id| id.as_raw() as usize)
}

impl Passes {
    fn new(host: &Host) -> windows::core::Result<Self> {
        // SAFETY: a direct-queue timestamp heap and a mapped read-back
        // buffer large enough for two u64s per slot.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            host.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 2 * PAIRS,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = host.read_back_buffer(16 * u64::from(PAIRS)).ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            Ok(Self {
                heap,
                back,
                data: data as usize,
                ticks_per_ms: host.queue.GetTimestampFrequency()? as f64 / 1000.0,
                free: (0..PAIRS).collect(),
                lists: HashMap::new(),
                retired: Vec::new(),
                serial: 0,
                sums: [(0, 0); 4],
                missed: 0,
            })
        }
    }

    fn collect(&mut self) {
        let serial = self.serial;
        let data = self.data as *const u64;
        let sums = &mut self.sums;
        let read = |r: &mut Recording, sums: &mut [(u64, u64); 4]| {
            if let Some((fence, value, at)) = &r.sent {
                // SAFETY: the fence is alive. UINT64_MAX means device removal.
                let done = unsafe { fence.GetCompletedValue() };
                if serial - at < PASS_AGE || done < *value || done == u64::MAX {
                    return false;
                }
                for &(i, work) in &r.pairs {
                    // SAFETY: this pair is inside the mapping, and the
                    // signal behind its latest writer is complete.
                    let (start, end) = unsafe {
                        let at = data.add(2 * i as usize);
                        (at.read_volatile(), at.add(1).read_volatile())
                    };
                    if start != 0 && end >= start {
                        let (ticks, count) = &mut sums[work as usize];
                        *ticks += end - start;
                        *count += 1;
                    }
                }
                r.sent = None;
            }
            true
        };
        let free = &mut self.free;
        self.retired.retain_mut(|r| {
            if !read(r, sums) {
                return true;
            }
            free.extend(r.pairs.iter().map(|&(i, _)| i));
            false
        });
        for r in self.lists.values_mut() {
            read(r, sums);
        }
    }
}

/// A pair in the same list as the work. Timestamps between commands on the
/// same queue give top-of-pipe-ish deltas: they estimate cost, and can
/// include earlier work a barrier waits for or overlap work outside the
/// pair. They are not an accounting of exclusive shader time.
pub(crate) struct Pass<'a> {
    list: &'a ID3D12GraphicsCommandList,
    slot: u32,
}

impl<'a> Pass<'a> {
    /// The list is already open. Use the plain D3D list so adding stamps
    /// cannot flush or reclassify any of the recorder's barriers.
    pub(crate) fn begin(host: &Host, list: &'a ID3D12GraphicsCommandList, work: Work) -> Option<Self> {
        if !pass_on() {
            return None;
        }
        let key = list_key(list)?;
        let mut made = PASSES.lock().unwrap_or_else(|e| e.into_inner());
        let passes = made
            .get_or_insert_with(|| {
                Passes::new(host)
                    .inspect_err(|e| tracing::info!(error = %e, "no stamps around our own passes"))
                    .ok()
            })
            .as_mut()?;
        let Some(slot) = passes.free.pop_front() else {
            passes.missed += 1;
            return None;
        };
        passes.lists.entry(key).or_default().pairs.push((slot, work));
        // SAFETY: this slot belongs to this recording until it goes away,
        // and until the queue is done with its latest use.
        unsafe { list.EndQuery(&passes.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * slot) };
        Some(Self { list, slot })
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let made = PASSES.lock().unwrap_or_else(|e| e.into_inner());
        let passes = made.as_ref().and_then(Option::as_ref).expect("the pass heap was made");
        let first = 2 * self.slot;
        // SAFETY: the same open list and live slot as at the start. Both
        // queries have been written before they are resolved.
        unsafe {
            self.list.EndQuery(&passes.heap, D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
            self.list.ResolveQueryData(&passes.heap, D3D12_QUERY_TYPE_TIMESTAMP, first, 2, &passes.back, u64::from(first) * 8);
        }
    }
}

/// Before sending a group of lists, mark their latest writers so the CPU
/// cannot read their old samples while a new execution is in flight.
pub(super) fn submitting(lists: &[Option<ID3D12CommandList>], fence: &ID3D12Fence, value: u64) {
    if !pass_on() {
        return;
    }
    let mut made = PASSES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(passes)) = made.as_mut() else { return };
    passes.serial += 1;
    for key in lists.iter().flatten().filter_map(list_key) {
        if let Some(r) = passes.lists.get_mut(&key) {
            if r.sent.is_some() {
                passes.missed += r.pairs.len() as u64;
            }
            r.sent = Some((fence.clone(), value, passes.serial));
        }
    }
    if passes.serial % 32 == 0 {
        passes.collect();
    }
}

/// The card's private lists are recorded anew each time, and the named
/// signal covers this recording's only execution.
pub(super) fn sent_once(list: &ID3D12GraphicsCommandList, fence: &ID3D12Fence, value: u64) {
    if !pass_on() {
        return;
    }
    let mut made = PASSES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(passes)) = made.as_mut()
        && let Some(key) = list_key(list)
        && let Some(mut r) = passes.lists.remove(&key)
    {
        r.sent = Some((fence.clone(), value, passes.serial));
        passes.retired.push(r);
    }
}

/// A title list's recording is being discarded. A slot can be used again
/// once no recording can name it and the last execution has been sampled.
pub(super) fn discard(list: &ID3D12GraphicsCommandList) {
    if !pass_on() {
        return;
    }
    let mut made = PASSES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(passes)) = made.as_mut()
        && let Some(key) = list_key(list)
        && let Some(r) = passes.lists.remove(&key)
    {
        if r.sent.is_some() {
            passes.retired.push(r);
        } else {
            passes.free.extend(r.pairs.into_iter().map(|(i, _)| i));
        }
    }
}

fn pass_line(frames: f64) {
    let mut made = PASSES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(passes)) = made.as_mut() else { return };
    passes.collect();
    let [(clamp, nc), (hash, nh), (steps, ns), (copy, np)] = std::mem::take(&mut passes.sums)
        .map(|(ticks, count)| (ticks as f64 / passes.ticks_per_ms / frames, count as f64 / frames));
    tracing::info!(
        "our own passes on the card per frame: clamps {clamp:.2} ms in {nc:.1}, hashes/compares {hash:.2} ms in {nh:.1}, \
         card steps {steps:.2} ms in {ns:.1}, copies {copy:.2} ms in {np:.1}; the rest of the working time is the title's (estimate)"
    );
    let missed = std::mem::take(&mut passes.missed);
    if missed > 0 {
        tracing::info!(missed, "our pass samples missed since the last line (ring full or list sent again before its stamps were read)");
    }
}

#[cfg(test)]
mod tests {
    use super::{Sums, TitleQueue};

    #[test]
    fn only_parts_with_lists_contribute_to_the_stamped_queue() {
        assert!(TitleQueue::of(&[1], &[0, 2], 2) == TitleQueue::Mixed);
        assert!(TitleQueue::of(&[1], &[2, 2], 2) == TitleQueue::Compute);
        assert!(TitleQueue::of(&[0, 1], &[0, 3, 2], 1) == TitleQueue::Copy);
        assert!(TitleQueue::of(&[], &[], 1) == TitleQueue::Ours);
    }

    #[test]
    fn submissions_add_up_without_counting_anything_twice() {
        let mut s = Sums::default();
        s.add(100, 150);
        s.add(140, 200); // began before the last one ended
        s.add(260, 270);
        assert_eq!((s.count, s.busy, s.between, s.longest, s.last), (3, 110, 60, 50, 270));
        // Never written, or nonsense: nothing.
        s.add(0, 0);
        s.add(300, 290);
        assert_eq!(s.count, 3);
        // Whole inside the last one.
        s.add(265, 268);
        assert_eq!((s.count, s.busy, s.between), (4, 110, 60));
    }
}
