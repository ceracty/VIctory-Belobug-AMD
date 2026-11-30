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
static POOL: Mutex<Vec<Arc<Heap>>> = Mutex::new(Vec::new());

struct Heap {
    placed: ID3D12Resource,
    heap: ID3D12Heap,
    cpu: usize,
    free: Mutex<Vec<u32>>,
}

impl Heap {
    fn take(self: &Arc<Self>) -> Option<Tile> {
        let index = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
        Some(Tile {
            heap: self.clone(),
            index,
            queued: false,
        })
    }

    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let mut heap: Option<ID3D12Heap> = None;
        let mut placed: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: creation and persistent mapping of a CPU-visible buffer.
        unsafe {
            device.CreateHeap(
                &D3D12_HEAP_DESC {
                    SizeInBytes: HEAP_BYTES,
                    Properties: D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_CUSTOM,
                        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                        CreationNodeMask: 1,
                        VisibleNodeMask: 1,
                    },
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                    ..Default::default()
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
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
        self.heap
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.index);
    }
}

fn take_tile(device: &ID3D12Device) -> windows::core::Result<Tile> {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    for heap in pool.iter() {
        if let Some(tile) = heap.take() {
            return Ok(tile);
        }
    }
    let heap = Arc::new(Heap::new(device)?);
    let tile = heap.take().unwrap();
    pool.push(heap);
    Ok(tile)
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
    ) -> Result<(ID3D12Resource, Self), Dense> {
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
        if committed.iter().all(|&tile| tile) {
            return Err(Dense::Full);
        }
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
        let mut tiles = Vec::with_capacity(committed.len());
        let mut bytes = 0;
        for mapped in committed {
            let tile = if mapped {
                let tile = take_tile(&host.device).map_err(|_| Dense::Allocation)?;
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
        Ok((
            buffer,
            Self {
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
                let missing = tiles
                    .iter_mut()
                    .zip(committed)
                    .enumerate()
                    .filter(|(_, (slot, committed))| slot.is_none() && *committed);
                let mut missing = missing.peekable();
                if missing.peek().is_some() && pending {
                    self.rescan();
                    blocked = true;
                } else {
                    for (i, (slot, _)) in missing {
                        match take_tile(&host.device) {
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
        POOL.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|heap| Arc::strong_count(heap) > 1);
    }
}

pub(crate) fn frame_line() -> String {
    if !on() {
        return String::new();
    }
    let capacity = CAPACITY.load(Relaxed);
    let mapped = MAPPED.load(Relaxed);
    let heaps = POOL.lock().unwrap_or_else(|e| e.into_inner()).len();
    let [bar, card, full, unsupported, allocation, query] =
        DENSE.each_ref().map(|n| n.load(Relaxed));
    format!(
        "; sparse windows (VICTORY_SPARSE_WINDOWS=1): {} windows, capacity {:.1} MB, tiles mapped {:.1} MB (saved {:.1} MB), pool heaps {} MB; tiles mapped later for committed pages {}; dense instead by reason {{BAR: {bar}, card: {card}, full: {full}, unsupported: {unsupported}, allocation: {allocation}, query: {query}}}; tile mapping calls {}; late allocation/query retries {}",
        WINDOWS.load(Relaxed),
        mb(capacity),
        mb(mapped),
        mb(capacity.saturating_sub(mapped)),
        heaps * (HEAP_BYTES as usize >> 20),
        LATER.load(Relaxed),
        CALLS.load(Relaxed),
        RETRIES.load(Relaxed)
    )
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
        let heap = Arc::new(Heap::new(&device).expect("mapped pool heap"));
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
