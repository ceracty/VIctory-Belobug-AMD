//! CPU-visible 64 KiB tiles for loose title windows.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::host::{Host, copy_mapped};
use crate::shadow::Shadow;

pub(crate) const TILE: usize = 64 << 10;
const HEAP_TILES: usize = 1024;
const HEAP_BYTES: u64 = (HEAP_TILES * TILE) as u64;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SPARSE_WINDOWS").is_some_and(|v| v == "1"))
}

pub(crate) fn bar_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    on() && *ON.get_or_init(|| std::env::var_os("VICTORY_SPARSE_BAR").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy)]
pub(crate) enum Dense {
    Bar,
    Card,
    Full,
    Unsupported,
    Allocation,
    Query,
}

static DENSE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn dense(reason: Dense) {
    DENSE[reason as usize].fetch_add(1, Relaxed);
}

static WINDOWS: AtomicU64 = AtomicU64::new(0);
static CAPACITY: AtomicU64 = AtomicU64::new(0);
static MAPPED: AtomicU64 = AtomicU64::new(0);
static LATER: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static RETRIES: AtomicU64 = AtomicU64::new(0);
static CHANGED: AtomicBool = AtomicBool::new(false);
static LIVE: Mutex<Vec<Weak<Shadow>>> = Mutex::new(Vec::new());
static REMAPPED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static SHARED_POOL: Mutex<Vec<Arc<Heap>>> = Mutex::new(Vec::new());
static BAR_POOL: Mutex<Vec<Arc<Heap>>> = Mutex::new(Vec::new());
static BAR_WINDOWS: AtomicU64 = AtomicU64::new(0);
static BAR_MAPPED: AtomicU64 = AtomicU64::new(0);
static BAR_LATE_SHARED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pool {
    Shared,
    Bar,
}

impl Pool {
    fn heaps(self) -> &'static Mutex<Vec<Arc<Heap>>> {
        match self {
            Self::Shared => &SHARED_POOL,
            Self::Bar => &BAR_POOL,
        }
    }

    fn properties(self) -> D3D12_HEAP_PROPERTIES {
        let mut properties = D3D12_HEAP_PROPERTIES {
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        match self {
            Self::Shared => {
                properties.Type = D3D12_HEAP_TYPE_CUSTOM;
                properties.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_WRITE_BACK;
                properties.MemoryPoolPreference = D3D12_MEMORY_POOL_L0;
            }
            Self::Bar => properties.Type = D3D12_HEAP_TYPE_GPU_UPLOAD,
        }
        properties
    }
}

struct Heap {
    pool: Pool,
    placed: ID3D12Resource,
    heap: ID3D12Heap,
    cpu: usize,
    free: Mutex<Vec<u32>>,
}

impl Heap {
    fn take(self: &Arc<Self>) -> Option<Tile> {
        let index = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
        if self.pool == Pool::Bar {
            BAR_MAPPED.fetch_add(TILE as u64, Relaxed);
        }
        Some(Tile {
            heap: self.clone(),
            index,
            queued: false,
        })
    }

    fn new(
        device: &ID3D12Device,
        pool: Pool,
        wait_for_mapping: bool,
    ) -> windows::core::Result<Self> {
        let mut heap: Option<ID3D12Heap> = None;
        let mut placed: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        let wait_for_mapping = pool == Pool::Bar && wait_for_mapping;
        let residency_flags = if wait_for_mapping {
            crate::host::not_resident()
        } else {
            D3D12_HEAP_FLAG_NONE
        };
        // SAFETY: creation and persistent mapping of a CPU-visible buffer.
        unsafe {
            device.CreateHeap(
                &D3D12_HEAP_DESC {
                    SizeInBytes: HEAP_BYTES,
                    Properties: pool.properties(),
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | residency_flags,
                    ..Default::default()
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            if wait_for_mapping {
                crate::host::resident(device, &heap)?;
                crate::host::mapped(device)?;
            }
            device.CreatePlacedResource(
                &heap,
                0,
                &desc(HEAP_BYTES),
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut placed,
            )?;
            let placed = placed.ok_or_else(windows::core::Error::empty)?;
            placed.Map(0, None, Some(&mut cpu))?;
            Ok(Self {
                pool,
                heap,
                placed,
                cpu: cpu as usize,
                free: Mutex::new((0..HEAP_TILES as u32).rev().collect()),
            })
        }
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        // SAFETY: all tiles have been released and no CPU access remains.
        unsafe { self.placed.Unmap(0, None) };
    }
}

struct Tile {
    heap: Arc<Heap>,
    index: u32,
    queued: bool,
}

fn location(offset: usize) -> (usize, usize) {
    (offset / TILE, offset % TILE)
}

impl Tile {
    fn pointer(&self, offset: usize) -> *mut u8 {
        (self.heap.cpu + self.index as usize * TILE + offset) as *mut u8
    }
}

impl Drop for Tile {
    fn drop(&mut self) {
        if self.heap.pool == Pool::Bar {
            BAR_MAPPED.fetch_sub(TILE as u64, Relaxed);
            crate::shadow::release_bar(TILE as u64);
        }
        self.heap
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.index);
    }
}

fn take_tile(
    device: &ID3D12Device,
    kind: Pool,
    pool: &mut Vec<Arc<Heap>>,
    grow: impl FnOnce() -> bool,
) -> windows::core::Result<Tile> {
    for heap in pool.iter() {
        if let Some(tile) = heap.take() {
            return Ok(tile);
        }
    }
    if !grow() {
        return Err(windows::core::Error::empty());
    }
    let heap = Arc::new(Heap::new(device, kind, true)?);
    let tile = heap.take().unwrap();
    pool.push(heap);
    Ok(tile)
}

fn shared_tile(device: &ID3D12Device) -> windows::core::Result<Tile> {
    let mut pool = SHARED_POOL.lock().unwrap_or_else(|e| e.into_inner());
    take_tile(device, Pool::Shared, &mut pool, || true)
}

fn bar_tile_room(limit: u64, mapped: u64) -> usize {
    (limit.saturating_sub(mapped) / TILE as u64) as usize
}

fn bar_room() -> usize {
    bar_tile_room(
        crate::shadow::window_mapped_most(),
        crate::shadow::window_bar_bytes(),
    )
}

fn bar_tiles(host: &Host, count: usize, require_all: bool) -> Option<Vec<Tile>> {
    let mut pool = BAR_POOL.lock().unwrap_or_else(|e| e.into_inner());
    let room = bar_room();
    if room == 0 || (require_all && room < count) || !crate::shadow::sparse_bar_room(host, 0) {
        return None;
    }
    let mut tiles = Vec::with_capacity(count.min(room));
    for _ in 0..count.min(room) {
        if !crate::shadow::charge_bar(TILE as u64) {
            break;
        }
        // Existing heaps already count toward DXGI usage. Only growth adds
        // physical VRAM usage, one whole heap at a time.
        match take_tile(&host.device, Pool::Bar, &mut pool, || {
            crate::shadow::sparse_bar_room(host, HEAP_BYTES)
        }) {
            Ok(tile) => tiles.push(tile),
            Err(_) => {
                crate::shadow::release_bar(TILE as u64);
                break;
            }
        }
    }
    if require_all && tiles.len() != count {
        return None;
    }
    Some(tiles)
}

fn desc(size: u64) -> D3D12_RESOURCE_DESC {
    crate::inplace::buffer_desc(size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
}

/// One bit per tile, including partially committed tiles.
fn committed(start: usize, len: usize) -> Option<Vec<bool>> {
    let mut tiles = vec![false; len / TILE];
    let end = start + len;
    let mut at = start;
    while at < end {
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: query metadata only.
        let queried = unsafe { mem::VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        let next = end.min((info.BaseAddress as usize).saturating_add(info.RegionSize));
        if queried == 0 || next <= at {
            return None;
        }
        if info.State == mem::MEM_COMMIT {
            tiles[(at - start) / TILE..(next - start).div_ceil(TILE)].fill(true);
        }
        at = next;
    }
    Some(tiles)
}

pub(crate) struct Backing {
    pool: Pool,
    tiles: Mutex<Vec<Option<Tile>>>,
    bytes: AtomicU64,
    scan: AtomicBool,
    len: usize,
}

impl Backing {
    pub(crate) fn new(
        host: &Host,
        start: usize,
        len: usize,
        pool: Pool,
    ) -> Result<(ID3D12Resource, Self), Dense> {
        if pool == Pool::Bar && bar_room() == 0 {
            return Err(Dense::Allocation);
        }
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: a correctly sized feature query.
        unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        }
        .map_err(|_| Dense::Unsupported)?;
        if options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0 {
            return Err(Dense::Unsupported);
        }
        let committed = committed(start, len).ok_or(Dense::Query)?;
        if pool == Pool::Shared && committed.iter().all(|&tile| tile) {
            return Err(Dense::Full);
        }
        let bar_count = if pool == Pool::Bar {
            let count = committed.iter().filter(|&&tile| tile).count();
            if count > bar_room() {
                return Err(Dense::Allocation);
            }
            count
        } else {
            0
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a row-major buffer begins in COMMON with NULL tiles.
        unsafe {
            host.device.CreateReservedResource(
                &desc(len as u64),
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        }
        .map_err(|_| Dense::Allocation)?;
        let buffer = buffer.ok_or(Dense::Allocation)?;
        let mut bar = if pool == Pool::Bar {
            bar_tiles(host, bar_count, true).ok_or(Dense::Allocation)?
        } else {
            Vec::new()
        }
        .into_iter();
        let mut tiles = Vec::with_capacity(committed.len());
        let mut bytes = 0;
        for mapped in committed {
            let tile = if mapped {
                let tile = if pool == Pool::Bar {
                    bar.next().unwrap()
                } else {
                    shared_tile(&host.device).map_err(|_| Dense::Allocation)?
                };
                // SAFETY: this tile is exclusively ours and is not yet mapped for GPU use.
                unsafe { tile.pointer(0).write_bytes(0, TILE) };
                bytes += TILE as u64;
                Some(tile)
            } else {
                None
            };
            tiles.push(tile);
        }
        WINDOWS.fetch_add(1, Relaxed);
        CAPACITY.fetch_add(len as u64, Relaxed);
        MAPPED.fetch_add(bytes, Relaxed);
        if pool == Pool::Bar {
            BAR_WINDOWS.fetch_add(1, Relaxed);
        }
        Ok((
            buffer,
            Self {
                pool,
                tiles: Mutex::new(tiles),
                bytes: AtomicU64::new(bytes),
                scan: AtomicBool::new(true),
                len,
            },
        ))
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes.load(Relaxed)
    }

    /// A pointer within one tile. Tiles only gain backing and remain owned
    /// by this window until it is released.
    pub(crate) fn pointer(&self, offset: usize) -> Option<*mut u8> {
        let (tile, within) = location(offset);
        self.tiles.lock().unwrap_or_else(|e| e.into_inner())[tile]
            .as_ref()
            .map(|tile| tile.pointer(within))
    }

    fn prepare(&self, host: &Host, shadow: &Shadow) -> (bool, bool) {
        let start = shadow.span().0 as usize;
        let pending = shadow.sparse_pending();
        let mut tiles = self.tiles.lock().unwrap_or_else(|e| e.into_inner());
        let mut retry = false;
        let mut blocked = false;
        if self.bytes() < self.len as u64 {
            if let Some(committed) = committed(start, self.len) {
                let missing_count = tiles
                    .iter()
                    .zip(&committed)
                    .filter(|(slot, committed)| slot.is_none() && **committed)
                    .count();
                if missing_count != 0 && pending {
                    self.rescan();
                    blocked = true;
                } else if missing_count != 0 {
                    let mut bar = if self.pool == Pool::Bar {
                        bar_tiles(host, missing_count, false).unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                    .into_iter();
                    let missing = tiles
                        .iter_mut()
                        .zip(committed)
                        .enumerate()
                        .filter(|(_, (slot, committed))| slot.is_none() && *committed);
                    for (i, (slot, _)) in missing {
                        match bar.next().map_or_else(|| shared_tile(&host.device), Ok) {
                            Ok(tile) => {
                                // Use the same fault-tolerant read as a dense refresh:
                                // a title mapping can change between query and copy.
                                // Populate even if write watching saw the NULL tile.
                                copy_mapped(
                                    tile.pointer(0),
                                    (start + i * TILE) as *const u8,
                                    TILE,
                                    false,
                                );
                                if self.pool == Pool::Bar && tile.heap.pool == Pool::Shared {
                                    BAR_LATE_SHARED.fetch_add(1, Relaxed);
                                }
                                *slot = Some(tile);
                                self.bytes.fetch_add(TILE as u64, Relaxed);
                                MAPPED.fetch_add(TILE as u64, Relaxed);
                                LATER.fetch_add(1, Relaxed);
                            }
                            Err(_) => {
                                retry = true;
                                break;
                            }
                        }
                    }
                }
            } else {
                retry = true;
            }
        }
        // Group by heap. Each region/range pair maps one tile.
        let mut groups: std::collections::BTreeMap<usize, Vec<(usize, u32)>> = Default::default();
        for (i, tile) in tiles.iter().enumerate() {
            if let Some(tile) = tile.as_ref().filter(|tile| !tile.queued) {
                groups
                    .entry(Arc::as_ptr(&tile.heap) as usize)
                    .or_default()
                    .push((i, tile.index));
            }
        }
        let mapped = !groups.is_empty();
        for group in groups.values() {
            let heap = &tiles[group[0].0].as_ref().unwrap().heap.heap;
            map_tiles(host.queue(), &shadow.buffer, heap, group);
            CALLS.fetch_add(1, Relaxed);
            for &(i, _) in group {
                tiles[i].as_mut().unwrap().queued = true;
            }
        }
        if retry {
            RETRIES.fetch_add(1, Relaxed);
            self.rescan();
        }
        (mapped, blocked)
    }

    fn rescan(&self) {
        self.scan.store(true, Relaxed);
        CHANGED.store(true, Relaxed);
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        if self.pool == Pool::Bar {
            BAR_WINDOWS.fetch_sub(1, Relaxed);
        }
        WINDOWS.fetch_sub(1, Relaxed);
        CAPACITY.fetch_sub(self.len as u64, Relaxed);
        MAPPED.fetch_sub(self.bytes(), Relaxed);
    }
}

pub(crate) fn register(shadow: &Arc<Shadow>) {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Arc::downgrade(shadow));
    CHANGED.store(true, Relaxed);
}

pub(crate) fn remapped(at: usize, len: usize) {
    if len != 0 && on() && WINDOWS.load(Relaxed) != 0 {
        REMAPPED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((at, at.saturating_add(len)));
        CHANGED.store(true, Relaxed);
    }
}

/// Under the submission lock, before asking the watch or refreshing copies.
pub(crate) fn prepare(host: &Host) -> bool {
    if !on() || !CHANGED.swap(false, Relaxed) {
        return false;
    }
    let mut notified = std::mem::take(&mut *REMAPPED.lock().unwrap_or_else(|e| e.into_inner()));
    notified.sort_unstable();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (start, end) in notified {
        match ranges.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => ranges.push((start, end)),
        }
    }
    let windows = {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        let windows: Vec<_> = live.iter().filter_map(Weak::upgrade).collect();
        live.retain(|window| window.strong_count() != 0);
        windows
    };
    let mut blocked = false;
    for shadow in windows {
        let backing = shadow.sparse.as_ref().unwrap();
        let (start, len) = shadow.span();
        let (start, end) = (start as usize, (start + len) as usize);
        let next = ranges.partition_point(|&(_, hi)| hi <= start);
        if !backing.scan.swap(false, Relaxed) && ranges.get(next).is_none_or(|&(lo, _)| lo >= end) {
            continue;
        }
        let (mapped, busy) = backing.prepare(host, &shadow);
        blocked |= busy;
        if mapped {
            // Even a mapping for a window this submission does not bind
            // belongs to the queue and must finish before its tiles go.
            crate::host::retire(shadow);
        }
    }
    blocked
}

pub(crate) fn trim() {
    if on() {
        for kind in [Pool::Shared, Pool::Bar] {
            kind.heaps()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|heap| Arc::strong_count(heap) > 1);
        }
    }
}

pub(crate) fn frame_line() -> String {
    if !on() {
        return String::new();
    }
    let capacity = CAPACITY.load(Relaxed);
    let mapped = MAPPED.load(Relaxed);
    let heap_mb = |kind: Pool| {
        kind.heaps().lock().unwrap_or_else(|e| e.into_inner()).len() * (HEAP_BYTES as usize >> 20)
    };
    let [bar, card, full, unsupported, allocation, query] =
        DENSE.each_ref().map(|n| n.load(Relaxed));
    let mut line = format!(
        "; sparse windows (VICTORY_SPARSE_WINDOWS=1): {} windows, capacity {:.1} MB, tiles mapped {:.1} MB (saved {:.1} MB), pool heaps {} MB; tiles mapped later for committed pages {}; dense instead by reason {{BAR: {bar}, card: {card}, full: {full}, unsupported: {unsupported}, allocation: {allocation}, query: {query}}}; tile mapping calls {}; late allocation/query retries {}",
        WINDOWS.load(Relaxed),
        mb(capacity),
        mb(mapped),
        mb(capacity.saturating_sub(mapped)),
        heap_mb(Pool::Shared),
        LATER.load(Relaxed),
        CALLS.load(Relaxed),
        RETRIES.load(Relaxed)
    );
    if bar_on() {
        use std::fmt::Write;
        let _ = write!(
            line,
            "; bar: {} windows, tiles mapped {:.1} MB, pool heaps {} MB, late tiles from shared {}",
            BAR_WINDOWS.load(Relaxed),
            mb(BAR_MAPPED.load(Relaxed)),
            heap_mb(Pool::Bar),
            BAR_LATE_SHARED.load(Relaxed)
        );
    }
    line
}

/// Queues non-overlapping tile mappings on the queue that uses the buffer.
/// The caller keeps both allocations alive through the queue's fence.
pub(crate) fn map_tiles(
    queue: &ID3D12CommandQueue,
    buffer: &ID3D12Resource,
    heap: &ID3D12Heap,
    tiles: &[(usize, u32)],
) {
    let regions: Vec<_> = tiles
        .iter()
        .map(|&(i, _)| D3D12_TILED_RESOURCE_COORDINATE {
            X: i as u32,
            ..Default::default()
        })
        .collect();
    let sizes = vec![
        D3D12_TILE_REGION_SIZE {
            NumTiles: 1,
            ..Default::default()
        };
        tiles.len()
    ];
    let offsets: Vec<_> = tiles.iter().map(|&(_, index)| index).collect();
    let counts = vec![1; tiles.len()];
    // SAFETY: each region/range pair names one valid tile. The placed
    // buffer is CPU-only and is never referenced by a GPU command.
    // Under D3D12's advanced aliasing model, GPU reuse of a physical
    // tile is ordered by separate ExecuteCommandLists calls and fences.
    unsafe {
        queue.UpdateTileMappings(
            buffer,
            regions.len() as u32,
            Some(regions.as_ptr()),
            Some(sizes.as_ptr()),
            heap,
            offsets.len() as u32,
            None,
            Some(offsets.as_ptr()),
            Some(counts.as_ptr()),
            D3D12_TILE_MAPPING_FLAG_NONE,
        )
    };
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1 << 20) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_properties_select_shared_write_back_or_gpu_upload() {
        let shared = Pool::Shared.properties();
        assert_eq!(shared.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(shared.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(shared.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        let bar = Pool::Bar.properties();
        assert_eq!(bar.Type, D3D12_HEAP_TYPE_GPU_UPLOAD);
        assert_eq!(bar.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_UNKNOWN);
        assert_eq!(bar.MemoryPoolPreference, D3D12_MEMORY_POOL_UNKNOWN);
        assert!(!std::ptr::eq(Pool::Shared.heaps(), Pool::Bar.heaps()));
    }

    #[test]
    fn bar_room_counts_whole_tiles_and_includes_existing_charges() {
        let tile = TILE as u64;
        let limit = 4 * tile;
        assert_eq!(bar_tile_room(limit, 0), 4);
        assert_eq!(bar_tile_room(limit, tile + 1), 2);
        assert_eq!(bar_tile_room(limit, 3 * tile), 1);
        assert_eq!(bar_tile_room(limit, 4 * tile), 0);
        assert_eq!(bar_tile_room(limit, 5 * tile), 0);
    }

    #[test]
    fn warp_reserved_buffer_reads_bar_and_late_shared_tiles() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else {
            eprintln!("WARP unavailable");
            return;
        };
        if !Host::supports_gpu_upload(&device) {
            eprintln!("WARP has no GPU_UPLOAD support");
            return;
        }
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: the feature query and resource creation write to test-owned storage.
        unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
                .unwrap();
            if options.TiledResourcesTier.0 < D3D12_TILED_RESOURCES_TIER_2.0 {
                eprintln!("WARP has no tier 2 NULL tile reads");
                return;
            }
            device
                .CreateReservedResource(
                    &desc((2 * TILE) as u64),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .unwrap();
        }
        let buffer = buffer.unwrap();
        // The test's WARP device is independent of the host's residency queue.
        let bar = Heap::new(&device, Pool::Bar, false).expect("mapped BAR pool heap");
        let shared = Heap::new(&device, Pool::Shared, false).expect("mapped shared pool heap");
        let mut rig = crate::inplace::Rig::new(&device).unwrap();
        // SAFETY: these mappings are live and no GPU work is using the tiles.
        unsafe {
            (bar.cpu as *mut u8).write_bytes(0x35, TILE);
            (shared.cpu as *mut u8).write_bytes(0x5a, TILE);
        }
        map_tiles(rig.queue(), &buffer, &bar.heap, &[(0, 0)]);
        let read = rig.fetch(&buffer, 0, 2 * TILE).unwrap();
        assert!(read[..TILE].iter().all(|&byte| byte == 0x35));
        assert!(read[TILE..].iter().all(|&byte| byte == 0));
        map_tiles(rig.queue(), &buffer, &shared.heap, &[(1, 0)]);
        let read = rig.fetch(&buffer, 0, 2 * TILE).unwrap();
        assert!(read[..TILE].iter().all(|&byte| byte == 0x35));
        assert!(read[TILE..].iter().all(|&byte| byte == 0x5a));
    }

    #[test]
    fn offsets_split_at_tile_boundaries() {
        assert_eq!(location(0), (0, 0));
        assert_eq!(location(TILE - 1), (0, TILE - 1));
        assert_eq!(location(TILE), (1, 0));
        assert_eq!(location(3 * TILE + 4096), (3, 4096));
    }

    #[test]
    fn committed_subpages_charge_only_their_intersecting_tiles() {
        // SAFETY: this test owns the reservation and queries only its range.
        unsafe {
            let base = mem::VirtualAlloc(
                std::ptr::null(),
                3 * TILE,
                mem::MEM_RESERVE,
                mem::PAGE_NOACCESS,
            );
            assert!(!base.is_null());
            let subpage = base.cast::<u8>().add(TILE + 4096).cast();
            assert_eq!(
                mem::VirtualAlloc(subpage, 4096, mem::MEM_COMMIT, mem::PAGE_READWRITE),
                subpage
            );
            assert_eq!(
                committed(base as usize, 3 * TILE),
                Some(vec![false, true, false])
            );
            assert_ne!(mem::VirtualFree(base, 0, mem::MEM_RELEASE), 0);
        }
    }

    #[test]
    fn a_released_pool_tile_is_reused_without_touching_its_neighbour() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else {
            eprintln!("WARP unavailable");
            return;
        };
        let heap = Arc::new(Heap::new(&device, Pool::Shared, false).expect("mapped pool heap"));
        let first = heap.take().unwrap();
        let next = heap.take().unwrap();
        assert_ne!(first.index, next.index);
        assert_eq!(next.pointer(0) as usize - first.pointer(0) as usize, TILE);
        let address = first.pointer(17);
        drop(first);
        let reused = heap.take().unwrap();
        assert_eq!(reused.pointer(17), address);
        assert!(!reused.queued);
        assert_eq!(heap.free.lock().unwrap().len(), HEAP_TILES - 2);
        drop((reused, next));
        assert_eq!(heap.free.lock().unwrap().len(), HEAP_TILES);
    }
}
