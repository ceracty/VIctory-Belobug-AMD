//! What a command allocator and its list cost in the PC's memory on this
//! machine's driver: the private bytes a thousand of them add, empty, after a
//! short recording and after a long one, and after a long one is reset and
//! recorded short again (allocators keep what they grew to).
//!
//! The runtime keeps one host list (an allocator and a list, and often a
//! second pair for its prelude) for each of the title's lists and their cut
//! parts: about 1,200 alive in a street. This says whether those allocators
//! are gigabytes or megabytes before their structure is changed.
//!
//! `cargo test -p victory-gpu --test allocator_cost -- --ignored --nocapture`
//! (`VICTORY_D3D12_ADAPTER` picks the adapter by part of its name; the one with
//! the most dedicated memory otherwise.)

#![cfg(windows)]

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
    c.PrivateUsage as u64
}

fn device() -> (ID3D12Device, String) {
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
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>().unwrap(), D3D_FEATURE_LEVEL_12_0, &mut device)
            .unwrap();
        (device.unwrap(), name)
    }
}

/// Records `commands` UAV barriers (a few dozen bytes each) and closes.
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

#[test]
#[ignore = "needs a hardware adapter; prints numbers"]
fn allocator_cost() {
    const N: usize = 1000;
    let (device, name) = device();
    println!("adapter: {name}");
    let mb = |b: i64| b as f64 / (1 << 20) as f64;
    for commands in [0usize, 20, 200, 2000] {
        let before = private_bytes();
        let mut kept = Vec::with_capacity(N);
        for _ in 0..N {
            // SAFETY: plain object creation.
            let (allocator, list) = unsafe {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                (allocator, list)
            };
            record(&list, commands);
            kept.push((allocator, list));
        }
        let grown = private_bytes() as i64 - before as i64;
        println!(
            "{N} allocators + lists, {commands:>4} commands each: {:8.1} MB private, {:7.1} KB each",
            mb(grown),
            grown as f64 / 1024.0 / N as f64
        );
        if commands == 2000 {
            // Reset and record short: what an allocator keeps.
            for (allocator, list) in &kept {
                // SAFETY: nothing executed these lists.
                unsafe {
                    allocator.Reset().unwrap();
                    list.Reset(allocator, None).unwrap();
                }
                record(list, 20);
            }
            let after = private_bytes() as i64 - before as i64;
            println!("  the same, reset and recorded with 20 commands: {:8.1} MB private", mb(after));
        }
        drop(kept);
        println!("  after letting them go: {:8.1} MB above the start", mb(private_bytes() as i64 - before as i64));
    }
    // Lists sharing one allocator: what a ring of allocators would cost.
    let before = private_bytes();
    // SAFETY: plain object creation; one list open on the allocator at a time.
    let lists: Vec<ID3D12GraphicsCommandList> = unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        (0..N)
            .map(|_| {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                record(&list, 20);
                list
            })
            .collect()
    };
    let grown = private_bytes() as i64 - before as i64;
    println!("{N} lists on ONE allocator, 20 commands each: {:8.1} MB private", mb(grown));
    drop(lists);
}
