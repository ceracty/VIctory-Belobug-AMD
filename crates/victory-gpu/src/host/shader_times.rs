//! Samples the title's commands on the drawing queue. As with the stamps
//! around our passes, the deltas can include waits or overlap other work.
//! They estimate where queue time goes, rather than exclusive shader time.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

use crate::pipeline::{Shader, host::HostPipeline};

use super::{Host, rec::Rec, spans::list_key};

const PAIRS: u32 = 65_536;
const RESERVE: u32 = 256;

static FRAME: AtomicU64 = AtomicU64::new(0);
static TIMES: Mutex<Option<Option<Times>>> = Mutex::new(None);

/// Zero disables the diagnostics. A bad interval uses the default.
fn every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        if std::env::var_os("VICTORY_SHADER_TIMES").is_some_and(|v| v == "1") {
            std::env::var("VICTORY_SHADER_TIMES_EVERY")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|&n| n > 0)
                .unwrap_or(8)
        } else {
            0
        }
    })
}

pub(super) fn on() -> bool {
    every() != 0
}

#[inline]
pub(crate) fn sampled() -> bool {
    let every = every();
    every != 0 && FRAME.load(Relaxed).is_multiple_of(every)
}

pub(super) fn presented() {
    if on() {
        FRAME.fetch_add(1, Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Kind {
    Draw,
    Dispatch,
    Mesh,
    Indirect,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Draw => "draw",
            Self::Dispatch => "dispatch",
            Self::Mesh => "mesh",
            Self::Indirect => "indirect",
        }
    }

    fn units(self) -> &'static str {
        match self {
            Self::Draw => "vertices_or_indices",
            Self::Dispatch | Self::Mesh => "groups",
            Self::Indirect => "max_records",
        }
    }
}

/// Shaders are interned for the run by full container hash. Their addresses
/// keep the command metadata small; the report spells out their hashes.
type Shaders = [usize; 2];
type Key = (Kind, Shaders);

#[derive(Clone, Copy)]
struct Command {
    key: Key,
    units: u64,
    instances: u64,
}

#[derive(Default)]
struct Sum {
    ticks: u64,
    count: u64,
    units: u64,
    instances: u64,
}

impl Sum {
    fn add(&mut self, ticks: u64, command: Command) {
        self.ticks += ticks;
        self.count += 1;
        self.units = self.units.saturating_add(command.units);
        self.instances = self.instances.saturating_add(command.instances);
    }
}

struct Recording {
    first: u32,
    capacity: u32,
    commands: Vec<Command>,
    /// The last writer owns the range until its signal has completed, even
    /// when its results aren't part of a sampled frame.
    sent: Option<(ID3D12Fence, u64, bool)>,
    ran: bool,
}

struct Times {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    data: usize,
    ticks_per_ms: f64,
    /// Free contiguous ranges, by their first pair. Return unused space at
    /// close, and the rest when neither a recording nor the GPU can use it.
    free: BTreeMap<u32, u32>,
    lists: HashMap<usize, Recording>,
    retired: Vec<Recording>,
    shaders: HashMap<Shaders, [Option<Arc<Shader>>; 2]>,
    described: HashSet<Shaders>,
    period: HashMap<Key, Sum>,
    total: HashMap<Key, Sum>,
    missed: u64,
    reported_misses: u64,
    reported_frames: u64,
    since: Instant,
    card: Coverage,
    card_total: Coverage,
    finished: bool,
}

#[derive(Default)]
struct Coverage {
    /// Keep the two kinds of card measurements separate when averaging.
    stamps: (f64, f64),
    clock: (f64, f64),
}

impl Coverage {
    fn add(&mut self, frames: f64, clock: f64, stamps: Option<f64>) {
        let (sum, count, ms) = if let Some(ms) = stamps {
            (&mut self.stamps.0, &mut self.stamps.1, ms)
        } else {
            (&mut self.clock.0, &mut self.clock.1, clock)
        };
        *sum += ms * frames;
        *count += frames;
    }

    fn average(&self) -> (f64, &'static str) {
        if self.stamps.1 > 0.0 {
            (self.stamps.0 / self.stamps.1, "submission_timestamps")
        } else if self.clock.1 > 0.0 {
            (self.clock.0 / self.clock.1, "frame_clock_estimate")
        } else {
            (f64::NAN, "unavailable")
        }
    }
}

impl Times {
    fn new(host: &Host) -> windows::core::Result<Self> {
        // SAFETY: a timestamp heap and a read-back mapping with two u64s
        // for every pair. The drawing queue supplies the clock frequency.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            host.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: PAIRS * 2,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = host
                .read_back_buffer(16 * u64::from(PAIRS))
                .ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            Ok(Self {
                heap,
                back,
                data: data as usize,
                ticks_per_ms: host.queue.GetTimestampFrequency()? as f64 / 1000.0,
                free: BTreeMap::from([(0, PAIRS)]),
                lists: HashMap::new(),
                retired: Vec::new(),
                shaders: HashMap::new(),
                described: HashSet::new(),
                period: HashMap::new(),
                total: HashMap::new(),
                missed: 0,
                reported_misses: 0,
                reported_frames: 0,
                since: Instant::now(),
                card: Coverage::default(),
                card_total: Coverage::default(),
                finished: false,
            })
        }
    }

    fn collect(&mut self) {
        let data = self.data;
        let period = &mut self.period;
        let total = &mut self.total;
        let missed = &mut self.missed;
        for recording in self.lists.values_mut() {
            read(recording, data, period, total, missed);
        }
        let free = &mut self.free;
        self.retired.retain_mut(|recording| {
            if !read(recording, data, period, total, missed) {
                return true;
            }
            release(free, recording.first, recording.capacity);
            false
        });
    }

    fn report(&mut self, whole_run: bool) {
        // Frame zero is sampled, as is every Nth frame after it. Count
        // presented samples even when every query of one was missed.
        let frames = FRAME.load(Relaxed).div_ceil(every());
        let samples = if whole_run {
            frames
        } else {
            frames - self.reported_frames
        };
        let missed = if whole_run {
            self.missed
        } else {
            self.missed - self.reported_misses
        };
        let sums = if whole_run { &self.total } else { &self.period };
        let scope = if whole_run { "run" } else { "interval" };
        let normalizer = self.ticks_per_ms * samples.max(1) as f64;
        let timed_ms = sums
            .values()
            .map(|s| s.ticks as f64 / normalizer)
            .sum::<f64>();
        let mut top: Vec<_> = sums.iter().collect();
        top.sort_unstable_by_key(|(_, sum)| std::cmp::Reverse(sum.ticks));
        for (&(kind, shaders), sum) in top.into_iter().take(if whole_run { 40 } else { 25 }) {
            let stages = &self.shaders[&shaders];
            let first = stages[0]
                .as_ref()
                .expect("a timed title pipeline has a shader");
            let key = stages[1].as_ref().map_or_else(
                || format!("{}:{}", first.stage, first.hash),
                |second| {
                    format!(
                        "{}:{},{}:{}",
                        first.stage, first.hash, second.stage, second.hash
                    )
                },
            );
            let instances = if kind == Kind::Draw {
                format!(", instances={}", sum.instances)
            } else {
                String::new()
            };
            tracing::info!(
                "shader times (VICTORY_SHADER_TIMES): {:.3} ms in {} commands, kind={}, key={key}, {}={}{instances}, scope={scope}",
                sum.ticks as f64 / normalizer,
                sum.count,
                kind.name(),
                kind.units(),
                sum.units
            );
            if self.described.insert(shaders) {
                for shader in stages.iter().flatten() {
                    shader.timing_details(&key);
                }
            }
        }
        let (card_ms, source) = if whole_run {
            self.card_total.average()
        } else {
            self.card.average()
        };
        let pending = self
            .lists
            .values()
            .chain(&self.retired)
            .filter(|r| r.sent.as_ref().is_some_and(|(_, _, count)| *count))
            .map(|r| r.commands.len())
            .sum::<usize>();
        tracing::info!(
            "shader times (VICTORY_SHADER_TIMES): {timed_ms:.3} timed ms per sampled frame vs {card_ms:.3} card working ms per frame, card_source={source}, sampled_frames={samples}, missed={missed}, pending={pending}, scope={scope}"
        );
        self.reported_frames = frames;
        self.reported_misses = self.missed;
        self.period.clear();
        self.card = Coverage::default();
        self.since = Instant::now();
    }
}

/// A range can grow only into its immediate successor. Coalesce ranges
/// when recordings go away so the read-back buffer can be reused in place.
fn release(free: &mut BTreeMap<u32, u32>, mut first: u32, mut count: u32) {
    if count == 0 {
        return;
    }
    if let Some(next) = free.remove(&(first + count)) {
        count += next;
    }
    if let Some((&before, &length)) = free.range(..first).next_back()
        && before + length == first
    {
        free.remove(&before);
        first = before;
        count += length;
    }
    free.insert(first, count);
}

fn read(
    r: &mut Recording,
    data: usize,
    period: &mut HashMap<Key, Sum>,
    total: &mut HashMap<Key, Sum>,
    missed: &mut u64,
) -> bool {
    let Some((fence, value, count)) = &r.sent else {
        return true;
    };
    // SAFETY: the fence is alive. Device removal reports UINT64_MAX.
    let done = unsafe { fence.GetCompletedValue() };
    if done == u64::MAX || done < *value {
        return false;
    }
    if *count {
        for (i, &command) in r.commands.iter().enumerate() {
            // SAFETY: the last writer of this pair was followed by this
            // fence, and submission takes the same lock before reuse.
            let (start, end) = unsafe {
                let at = (data as *const u64).add(2 * (r.first as usize + i));
                (at.read_volatile(), at.add(1).read_volatile())
            };
            if end >= start {
                period
                    .entry(command.key)
                    .or_default()
                    .add(end - start, command);
                total
                    .entry(command.key)
                    .or_default()
                    .add(end - start, command);
            } else {
                *missed += 1;
            }
        }
    }
    r.sent = None;
    true
}

/// A stamp on either side of one command. Use the already prepared D3D
/// list so stamps do not affect the recorder's barrier decisions.
pub(crate) struct Stamp<'a> {
    list: &'a ID3D12GraphicsCommandList,
    heap: ID3D12QueryHeap,
    first: u32,
}

impl<'a> Stamp<'a> {
    pub(crate) fn begin(
        rec: &Rec,
        list: &'a ID3D12GraphicsCommandList,
        pipeline: Option<&HostPipeline>,
        kind: Kind,
        units: u64,
        instances: u64,
    ) -> Option<Self> {
        let pipeline = pipeline?;
        let host = super::made_host()?;
        let cached = rec.shader_times_id.load(Relaxed);
        let id = if cached != 0 { cached } else { list_key(list)? };
        let mut state = TIMES.lock().unwrap_or_else(|e| e.into_inner());
        let times = state
            .get_or_insert_with(|| {
                Times::new(host)
                    .inspect_err(|e| tracing::info!(error = %e, "no stamps around title shaders"))
                    .ok()
            })
            .as_mut()?;
        if times.finished {
            return None;
        }
        if !times.lists.contains_key(&id) {
            // SAFETY: the interface is live. Title lists are sent by the
            // drawing queue, and a copy list cannot use this heap.
            let ty = unsafe { list.GetType() };
            if ty != D3D12_COMMAND_LIST_TYPE_DIRECT && ty != D3D12_COMMAND_LIST_TYPE_COMPUTE {
                return None;
            }
            if times.free.is_empty() {
                times.collect();
            }
            let Some((&first, &available)) = times
                .free
                .iter()
                .find(|&(_, &count)| count >= RESERVE)
                .or_else(|| times.free.iter().max_by_key(|(_, count)| *count))
            else {
                times.missed += 1;
                return None;
            };
            times.free.remove(&first);
            let capacity = available.min(RESERVE);
            if available > capacity {
                times.free.insert(first + capacity, available - capacity);
            }
            times.lists.insert(
                id,
                Recording {
                    first,
                    capacity,
                    commands: Vec::new(),
                    sent: None,
                    ran: false,
                },
            );
            rec.shader_times_id.store(id, Relaxed);
        }
        let r = times.lists.get_mut(&id)?;
        let used = r.commands.len() as u32;
        if used == r.capacity {
            let after = r.first + used;
            let Some(available) = times.free.remove(&after) else {
                times.missed += 1;
                return None;
            };
            let more = available.min(r.capacity);
            r.capacity += more;
            if available > more {
                times.free.insert(after + more, available - more);
            }
        }
        let stages = [pipeline.stages.first(), pipeline.stages.get(1)];
        let shaders = stages.map(|s| s.map_or(0, |s| Arc::as_ptr(&s.shader) as usize));
        times
            .shaders
            .entry(shaders)
            .or_insert_with(|| stages.map(|s| s.map(|s| Arc::clone(&s.shader))));
        r.commands.push(Command {
            key: (kind, shaders),
            units,
            instances,
        });
        let first = 2 * (r.first + used);
        // SAFETY: the pair belongs to this still-open recording.
        unsafe { list.EndQuery(&times.heap, D3D12_QUERY_TYPE_TIMESTAMP, first) };
        Some(Self {
            list,
            heap: times.heap.clone(),
            first,
        })
    }
}

impl Drop for Stamp<'_> {
    fn drop(&mut self) {
        // SAFETY: the same open list and reserved pair as at the start.
        unsafe {
            self.list
                .EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, self.first + 1)
        };
    }
}

/// Resolve just the written pairs in one call, after all of their end
/// stamps. The unused part of the reservation is now available to others.
pub(super) fn closing(id: usize, list: &ID3D12GraphicsCommandList) {
    let mut state = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(times) = state.as_mut().and_then(Option::as_mut)
        && let Some(r) = times.lists.get_mut(&id)
    {
        let count = r.commands.len() as u32;
        release(&mut times.free, r.first + count, r.capacity - count);
        r.capacity = count;
        if count == 0 {
            return;
        }
        let first = 2 * r.first;
        // SAFETY: all these queries were written on this open list, and the
        // read-back range belongs to it until its last writer is done.
        unsafe {
            list.ResolveQueryData(
                &times.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                first,
                2 * count,
                &times.back,
                u64::from(first) * 8,
            )
        };
    }
}

pub(super) fn submitting(lists: &[Option<ID3D12CommandList>], fence: &ID3D12Fence, value: u64) {
    let mut state = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(times) = state.as_mut().and_then(Option::as_mut) else {
        return;
    };
    if times.lists.is_empty() || times.finished {
        return;
    }
    for id in lists.iter().flatten().filter_map(list_key) {
        if let Some(r) = times.lists.get_mut(&id) {
            if !read(
                r,
                times.data,
                &mut times.period,
                &mut times.total,
                &mut times.missed,
            ) && r.sent.as_ref().is_some_and(|(_, _, count)| *count)
            {
                times.missed += r.commands.len() as u64;
            }
            // The first execution belongs to the selected recording even
            // if the submitter has fallen behind the presenting thread.
            r.sent = Some((fence.clone(), value, !r.ran || sampled()));
            r.ran = true;
        }
    }
}

pub(super) fn discard(id: usize) {
    let mut state = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(times) = state.as_mut().and_then(Option::as_mut)
        && let Some(mut r) = times.lists.remove(&id)
    {
        if read(
            &mut r,
            times.data,
            &mut times.period,
            &mut times.total,
            &mut times.missed,
        ) {
            release(&mut times.free, r.first, r.capacity);
        } else {
            times.retired.push(r);
        }
    }
}

pub(super) fn line(frames: f64, clock: f64, stamps: Option<f64>) {
    if !on() {
        return;
    }
    let mut state = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(times) = state.as_mut().and_then(Option::as_mut)
        && !times.finished
    {
        times.card.add(frames, clock, stamps);
        times.card_total.add(frames, clock, stamps);
        times.collect();
        if times.since.elapsed() >= Duration::from_secs(10)
            && FRAME.load(Relaxed).div_ceil(every()) > times.reported_frames
        {
            times.report(false);
        }
    }
}

/// At the title's exit, let already submitted work finish for up to a
/// second. Never read through an incomplete signal or wait on the queue
/// while holding the lock used by the submitter.
pub(crate) fn finish() {
    if !on() {
        return;
    }
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        {
            let mut state = TIMES.lock().unwrap_or_else(|e| e.into_inner());
            let Some(times) = state.as_mut().and_then(Option::as_mut) else {
                return;
            };
            if times.finished {
                return;
            }
            times.collect();
            if !times
                .lists
                .values()
                .chain(&times.retired)
                .any(|r| r.sent.as_ref().is_some_and(|(_, _, count)| *count))
                || Instant::now() >= until
            {
                times.report(true);
                times.finished = true;
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
