//! Free memory of the process's heaps handed back to Windows now and then
//! (`VICTORY_HEAP_TRIM=<seconds>`; off by default).
//!
//! The memory map's "process heap segments" (segments of 15.8 MB) held
//! 2.9 GB, 0.9 GB of it in physical memory, on a 16 GB PC with 362 MB free
//! (run 2026-11-27-164351, RTX 4070 Laptop): blocks under about half a
//! megabyte of ours (0.8 GB alive), of the graphics runtime and of the
//! driver, whose command lists come and go by the thousand. What is freed
//! there stays committed in the heaps' caches and free lists; a heap gives
//! it back only now and then, and Windows then pages it out like live
//! memory. `HeapSetInformation(NULL, HeapOptimizeResources)` asks every heap
//! of the process with a low-fragmentation front end to empty its caches and
//! decommit what is free (heaps made `HEAP_NO_SERIALIZE` have no such front
//! end, so are left alone). Each heap is locked meanwhile, as by any
//! allocation; the call runs on a thread of its own.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Seconds between trims: `VICTORY_HEAP_TRIM=<seconds>`; unset, `0` or not
/// a number: no trimming (as before). 10 to 30 suits a 16 GB PC.
fn period() -> Option<std::time::Duration> {
    let seconds: u64 = std::env::var("VICTORY_HEAP_TRIM").ok()?.trim().parse().ok()?;
    (seconds > 0).then(|| std::time::Duration::from_secs(seconds))
}

/// Trims made, and the private bytes they let go of: the process's commit
/// before less after each, never below zero. Other threads allocate and
/// free meanwhile, so this is an estimate either way.
static TRIMMED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Starts the trimming thread if it is asked for; once per process.
pub(crate) fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(period) = period() else {
            return;
        };
        tracing::info!(seconds = period.as_secs(), "process heaps trimmed every so often (VICTORY_HEAP_TRIM)");
        let spawned = std::thread::Builder::new().name("victory-heap-trim".into()).spawn(move || {
            loop {
                std::thread::sleep(period);
                if !trim() {
                    return;
                }
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "the heap trimming thread did not start");
        }
    });
}

/// The process's private bytes (its commit), if Windows says.
fn private_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    ok.then_some(c.PagefileUsage as u64)
}

/// One trim; `false` if Windows refuses the request (older than 8.1, or
/// Wine), after which there are no more.
fn trim() -> bool {
    use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    /// `HEAP_OPTIMIZE_RESOURCES_INFORMATION` (not in windows-sys' memory
    /// module).
    #[repr(C)]
    struct Optimize {
        version: u32,
        flags: u32,
    }
    const CURRENT_VERSION: u32 = 1;
    let info = Optimize { version: CURRENT_VERSION, flags: 0 };
    let before = private_bytes();
    let started = std::time::Instant::now();
    // SAFETY: no heap handle (all of the process's), and a structure of the
    // class's size that outlives the call.
    let ok = unsafe {
        HeapSetInformation(std::ptr::null_mut(), HeapOptimizeResources, (&raw const info).cast(), size_of::<Optimize>())
    } != 0;
    if !ok {
        tracing::warn!(error = %std::io::Error::last_os_error(), "process heaps cannot be trimmed here (VICTORY_HEAP_TRIM)");
        return false;
    }
    let freed = match (before, private_bytes()) {
        (Some(before), Some(after)) => before.saturating_sub(after),
        _ => 0,
    };
    let n = TRIMMED[0].fetch_add(1, Relaxed) + 1;
    let all = TRIMMED[1].fetch_add(freed, Relaxed) + freed;
    // Said for the 1st, 2nd, 4th.. trim.
    if n.is_power_of_two() {
        tracing::info!(
            "process heaps trimmed (VICTORY_HEAP_TRIM): {n} times, the last let go of {} MB in {:.1} ms, {} MB in all",
            freed >> 20,
            started.elapsed().as_secs_f64() * 1e3,
            all >> 20
        );
    }
    true
}

/// Trims made and private bytes they let go of, for the memory line.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn trimmed() -> [u64; 2] {
    [TRIMMED[0].load(Relaxed), TRIMMED[1].load(Relaxed)]
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_trim_is_accepted_and_keeps_live_blocks() {
        let blocks: Vec<Vec<u8>> = (0..1024).map(|i| vec![i as u8; 1000]).collect();
        let freed: Vec<Vec<u8>> = (0..4096).map(|_| vec![0u8; 2000]).collect();
        drop(freed);
        assert!(super::trim());
        assert!(blocks.iter().enumerate().all(|(i, b)| b.iter().all(|&x| x == i as u8)));
        assert!(super::trimmed()[0] >= 1);
    }
}
