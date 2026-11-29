//! Whether this machine's card offers buffers in its own memory that the CPU
//! maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`, resizable BAR), and which of the two
//! budgets such a buffer counts against: the card's own memory or the PC's
//! memory shared with the card.
//!
//! On a 16 GB PC with an 8 GB card the windows of title memory sit in the PC's
//! memory shared with the card (budget ~7.4 GB), and the device was lost each
//! time that use reached the budget. `VICTORY_WINDOWS_BAR_MB` puts windows in
//! a buffer like this one instead: this says whether that moves their bytes
//! out of the shared budget on this driver.
//!
//! `cargo test -p victory-gpu --test gpu_upload_probe -- --ignored --nocapture`
//! (`VICTORY_D3D12_ADAPTER` picks the adapter by part of its name; the one with
//! the most dedicated memory otherwise.)

#![cfg(windows)]

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

fn device() -> (ID3D12Device, IDXGIAdapter3, String) {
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
        D3D12CreateDevice(&adapter.cast::<IDXGIAdapter>().unwrap(), D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
        (device.unwrap(), adapter.cast().unwrap(), name)
    }
}

/// Use in MB of the card's own memory and of the PC's memory shared with it.
fn uses(adapter: &IDXGIAdapter3) -> (u64, u64) {
    let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: plain queries into sized structures.
    unsafe {
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local).unwrap();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared).unwrap();
    }
    (local.CurrentUsage >> 20, shared.CurrentUsage >> 20)
}

fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let state = if kind == D3D12_HEAP_TYPE_UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
    // SAFETY: plain creation of a buffer.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    Ok(made.unwrap())
}

#[test]
#[ignore = "needs a D3D12 card; run by hand"]
fn gpu_upload_heap_counts_against_the_card() {
    let (device, adapter, name) = device();
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut options).cast(), size_of_val(&options) as u32)
            .is_ok()
    };
    let supported = ok && options.GPUUploadHeapSupported.as_bool();
    println!("{name}: options16 queried {ok}, GPU upload heap supported {supported}");
    const SIZE: u64 = 512 << 20;
    for (label, kind) in [("upload (the PC's memory)", D3D12_HEAP_TYPE_UPLOAD), ("GPU upload (the card's)", D3D12_HEAP_TYPE_GPU_UPLOAD)] {
        let before = uses(&adapter);
        match buffer(&device, kind, SIZE) {
            Ok(b) => {
                let mut data = std::ptr::null_mut();
                // SAFETY: mapping and writing a live CPU-visible buffer of SIZE bytes.
                let mapped = unsafe { b.Map(0, None, Some(&mut data)) };
                if mapped.is_ok() {
                    let t = std::time::Instant::now();
                    // SAFETY: SIZE bytes mapped above.
                    unsafe { std::ptr::write_bytes(data.cast::<u8>(), 0x5a, SIZE as usize) };
                    let ms = t.elapsed().as_secs_f64() * 1000.0;
                    let after = uses(&adapter);
                    println!(
                        "{label}: 512 MB made, written by the CPU in {ms:.1} ms; card's own memory {} -> {} MB, PC's shared {} -> {} MB",
                        before.0, after.0, before.1, after.1
                    );
                } else {
                    println!("{label}: made but not mapped: {mapped:?}");
                }
            }
            Err(e) => println!("{label}: not made: {e}"),
        }
    }
}
