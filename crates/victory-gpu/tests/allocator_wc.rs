//! Whether command allocators are the write-combined groups of 32 and 64 MB
//! in the memory map, and whether a reset gives any of it back.
//!
//! Run 2026-11-29-175015 (RTX 4070 Laptop, 16 GB): 40 of 64 MB and 64 of
//! 32 MB write-combined allocations that none of ours are (staging blocks,
//! list scratch and the memory submissions send up from are named), and 45
//! of 32 MB private ones, with 127 shared command allocators alive
//! (`host/alloc.rs`: a slab takes 32 lists' recordings before its reset).
//! This makes 128 allocators, records 32 lists into each as a slab does,
//! and walks the process's memory as the memory map does: after recording,
//! after the allocators are reset and record one short list, and after they
//! are let go.
//!
//! `cargo test -p victory-gpu --test allocator_wc -- --ignored --nocapture`
//! (`VICTORY_D3D12_ADAPTER` picks the adapter by part of its name; the one with
//! the most dedicated memory otherwise.)

#![cfg(windows)]

use std::collections::BTreeMap;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// The process's committed memory: write-combined bytes, their allocations
/// by size in MB (count), and other private bytes.
fn walk() -> (u64, BTreeMap<u64, u64>, u64) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let mut by_base: BTreeMap<usize, u64> = BTreeMap::new();
    let mut private = 0u64;
    let mut at = 0usize;
    loop {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a query of our own address space into a sized structure.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if got == 0 {
            break;
        }
        if info.State == MEM_COMMIT {
            if info.Protect & PAGE_WRITECOMBINE != 0 {
                *by_base.entry(info.AllocationBase as usize).or_default() += info.RegionSize as u64;
            } else if info.Type == MEM_PRIVATE {
                private += info.RegionSize as u64;
            }
        }
        let next = info.BaseAddress as usize + info.RegionSize;
        if next <= at {
            break;
        }
        at = next;
    }
    let mut groups = BTreeMap::new();
    let mut wc = 0;
    for bytes in by_base.values() {
        wc += bytes;
        *groups.entry(bytes.div_ceil(1 << 20)).or_default() += 1;
    }
    (wc, groups, private)
}

/// The card's use of the PC's memory (`QueryVideoMemoryInfo`, NON_LOCAL), as
/// the memory line's "the PC's memory shared with it": whether what the
/// driver keeps counts against that budget.
fn non_local() -> u64 {
    use std::sync::OnceLock;
    // The adapter the device is made on ([`adapter`]), not merely the first.
    static ADAPTER: OnceLock<Option<IDXGIAdapter3>> = OnceLock::new();
    let adapter = ADAPTER.get_or_init(|| adapter().0.cast::<IDXGIAdapter3>().ok());
    let Some(adapter) = adapter else { return 0 };
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: a sized structure for node 0.
    let _ = unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut info) };
    info.CurrentUsage
}

fn say(what: &str, base: &(u64, BTreeMap<u64, u64>, u64)) {
    let now = walk();
    println!("    the card's use of the PC's memory (NON_LOCAL): {:.1} MB", non_local() as f64 / (1 << 20) as f64);
    let mb = |b: i64| b as f64 / (1 << 20) as f64;
    let big: Vec<String> = now
        .1
        .iter()
        .filter(|(size, _)| **size >= 8)
        .map(|(size, count)| {
            let before = base.1.get(size).copied().unwrap_or(0);
            format!("{count} of {size} MB ({:+})", *count as i64 - before as i64)
        })
        .collect();
    println!(
        "{what}: write-combined {:+8.1} MB, other private {:+8.1} MB; write-combined allocations of 8 MB and more: {}",
        mb(now.0 as i64 - base.0 as i64),
        mb(now.2 as i64 - base.2 as i64),
        big.join(", ")
    );
}

/// The hardware adapter whose name has `VICTORY_D3D12_ADAPTER` in it, or any,
/// with the most dedicated memory, and its name.
fn adapter() -> (IDXGIAdapter1, String) {
    // SAFETY: plain factory and adapter queries.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let wanted = std::env::var("VICTORY_D3D12_ADAPTER").ok().map(|s| s.to_lowercase());
        let mut best: Option<(IDXGIAdapter1, String, usize)> = None;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let desc = adapter.GetDesc1().unwrap();
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
            let fits = wanted.as_ref().is_none_or(|w| name.to_lowercase().contains(w));
            if fits && best.as_ref().is_none_or(|b| desc.DedicatedVideoMemory > b.2) {
                best = Some((adapter, name, desc.DedicatedVideoMemory));
            }
        }
        let (adapter, name, _) = best.expect("no hardware adapter");
        (adapter, name)
    }
}

fn device() -> (ID3D12Device, String) {
    let (adapter, name) = adapter();
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain device creation on a hardware adapter.
    unsafe { D3D12CreateDevice(&adapter.cast::<IDXGIAdapter>().unwrap(), D3D_FEATURE_LEVEL_12_0, &mut device).unwrap() };
    (device.unwrap(), name)
}

/// Records `commands` UAV barriers and closes.
fn record(list: &ID3D12GraphicsCommandList, commands: usize) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    // SAFETY: an open list; a UAV barrier on no resource is legal.
    unsafe {
        for _ in 0..commands {
            list.ResourceBarrier(std::slice::from_ref(&barrier));
        }
        list.Close().unwrap();
    }
}

/// Committed upload buffers of `bytes`, mapped (as texture staging and list
/// scratch are).
fn upload_buffers(device: &ID3D12Device, count: usize, bytes: u64) -> Vec<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    (0..count)
        .map(|_| {
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain object creation and a map of a whole upload buffer.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        None,
                        &mut made,
                    )
                    .unwrap();
                let made = made.unwrap();
                let mut data = std::ptr::null_mut();
                made.Map(0, None, Some(&mut data)).unwrap();
                made
            }
        })
        .collect()
}

#[test]
#[ignore = "needs a hardware adapter; prints numbers"]
fn upload_buffers_and_write_combined_memory() {
    let (device, name) = device();
    println!("adapter: {name}");
    for (count, kib) in [(2000usize, 256u64), (500, 1024), (100, 4096), (20, 32 * 1024)] {
        let base = walk();
        let kept = upload_buffers(&device, count, kib << 10);
        say(&format!("{count} upload buffers of {kib} KiB ({} MB)", (count as u64 * kib) >> 10), &base);
        drop(kept);
        say("  let go", &base);
    }
}

/// What one opening of a list on an allocator costs the driver's pool, for
/// one shape given as `VICTORY_PROBE=<allocators>,<openings>,<commands>` (one
/// shape per run: the pool never shrinks, so each needs a process of its own).
#[test]
#[ignore = "needs a hardware adapter and VICTORY_PROBE; prints numbers"]
fn opening_cost() {
    let Some(shape) = std::env::var("VICTORY_PROBE").ok() else {
        println!("VICTORY_PROBE=<allocators>,<openings>,<commands>: skipped");
        return;
    };
    let n: Option<Vec<usize>> = shape.split(',').map(|v| v.trim().parse().ok()).collect();
    let Some([allocators, openings, commands]) = n.as_deref().and_then(|n| <[usize; 3]>::try_from(n).ok()) else {
        panic!("VICTORY_PROBE={shape}: three whole numbers, <allocators>,<openings>,<commands>")
    };
    assert!(allocators > 0 && openings > 0, "VICTORY_PROBE={shape}: allocators and openings from 1");
    let (device, _) = device();
    let (before, base) = (non_local(), walk());
    // SAFETY: plain object creation and use; one list open on an allocator
    // at a time, nothing executed.
    let kept: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> = unsafe {
        (0..allocators)
            .map(|_| {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                record(&list, commands);
                for _ in 1..openings {
                    list.Reset(&allocator, None).unwrap();
                    record(&list, commands);
                }
                (allocator, list)
            })
            .collect()
    };
    let grown = non_local().saturating_sub(before);
    let wc = walk().0.saturating_sub(base.0);
    println!(
        "PROBE {allocators} allocators x {openings} openings x {commands} commands: NON_LOCAL +{:.1} MB, write-combined +{:.1} MB, {:.1} KB an opening",
        grown as f64 / (1 << 20) as f64,
        wc as f64 / (1 << 20) as f64,
        grown as f64 / 1024.0 / (allocators * openings) as f64
    );
    drop(kept);
}

#[test]
#[ignore = "needs a hardware adapter; prints numbers"]
fn shared_allocators_and_write_combined_memory() {
    const ALLOCATORS: usize = 128;
    const OPENINGS: usize = 32;
    let (device, name) = device();
    println!("adapter: {name}");
    for commands in [200usize, 2000] {
        let base = walk();
        // SAFETY: plain object creation and use; one list open on an
        // allocator at a time, nothing executed.
        let kept: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> = unsafe {
            (0..ALLOCATORS)
                .map(|_| {
                    let allocator: ID3D12CommandAllocator =
                        device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                    let list: ID3D12GraphicsCommandList =
                        device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                    record(&list, commands);
                    for _ in 1..OPENINGS {
                        list.Reset(&allocator, None).unwrap();
                        record(&list, commands);
                    }
                    (allocator, list)
                })
                .collect()
        };
        say(&format!("{ALLOCATORS} allocators x {OPENINGS} lists x {commands} commands"), &base);
        // SAFETY: nothing executed these lists.
        unsafe {
            for (allocator, list) in &kept {
                allocator.Reset().unwrap();
                list.Reset(allocator, None).unwrap();
                record(list, 20);
            }
        }
        say("  the same allocators reset, one list of 20 commands each", &base);
        drop(kept);
        say("  the allocators let go", &base);
    }
}
