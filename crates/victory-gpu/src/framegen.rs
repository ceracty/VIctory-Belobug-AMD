//! AMD FidelityFX FSR 3.1 frame generation on the direct presentation queue.
//! Ported from ReVIctory 925ac0a (ReTerryDavis and contributors), with Port Gellhorn's Series S fixes (luannzin).
//!
//! 2026-12-04: Use the PC upscaler's depth and motion to interpolate gameplay
//! on Series S while showing frames without a prepare normally.
//!
//! The FFI below is written by hand after the public API headers of AMD's
//! FidelityFX SDK v2.4.0 (`ffx_api.h`, `ffx_api_types.h`,
//! `ffx_framegeneration.h`, `dx12/ffx_api_framegeneration_dx12.h`;
//! Copyright (c) Advanced Micro Devices, Inc., MIT licence): type ids and
//! the layouts of the few descriptions used, nothing else of the headers.

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// The DLL frame generation needs, next to the upscaler's.
pub const DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";

mod ffi {
    use std::ffi::c_void;

    pub const OK: u32 = 0;
    pub const UNKNOWN_DESCTYPE: u32 = 2;
    pub const NO_PROVIDER: u32 = 4;
    pub const PARAMETER: u32 = 6;
    pub const NO_SUPPORT_NEW_DESCTYPE: u32 = 7;

    pub const BACKEND_DX12: u64 = 2;
    pub const GET_VERSIONS: u64 = 4;
    pub const OVERRIDE_VERSION: u64 = 5;

    pub const CREATE_FRAMEGENERATION: u64 = 0x2_0001;
    pub const CONFIGURE_FRAMEGENERATION: u64 = 0x2_0002;
    pub const PREPARE: u64 = 0x2_0004;
    pub const PREPARE_V2: u64 = 0x2_000c;
    pub const CREATE_FRAMEGENERATION_VERSION: u64 = 0x2_000e;
    /// 4.0.2, as `(major << 22) | (minor << 12) | patch`.
    pub const FRAMEGENERATION_VERSION: u32 = (4 << 22) | 2;

    pub const SWAPCHAIN_FOR_HWND: u64 = 0x3_0006;
    pub const SWAPCHAIN_WAIT_FOR_PRESENTS: u64 = 0x3_0007;
    pub const SWAPCHAIN_VERSION: u64 = 0x3_000b;
    /// 4.0.0.
    pub const SWAPCHAIN_DX12_VERSION: u32 = 4 << 22;

    // Creation flags of frame generation (bits 1 to 4 are the upscaler's).
    pub const DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
    pub const MOTION_VECTORS_JITTER_CANCELLATION: u32 = 1 << 2;
    pub const DEPTH_INVERTED: u32 = 1 << 3;
    pub const DEPTH_INFINITE: u32 = 1 << 4;
    pub const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

    // Resource description values.
    pub const TEXTURE_2D: u32 = 2;
    pub const STATE_PIXEL_COMPUTE_READ: u32 = 0x4 | 0x8;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Header {
        pub kind: u64,
        pub next: *mut Header,
    }

    impl Header {
        pub const fn new(kind: u64) -> Header {
            Header {
                kind,
                next: std::ptr::null_mut(),
            }
        }
    }

    /// A resource, its description (type, format, width, height, depth,
    /// mips, flags, usage) and its state.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Resource {
        pub resource: *mut c_void,
        pub description: [u32; 8],
        pub state: u32,
    }

    impl Resource {
        pub const EMPTY: Resource = Resource {
            resource: std::ptr::null_mut(),
            description: [0; 8],
            state: 0,
        };
    }

    #[repr(C)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub width: i32,
        pub height: i32,
    }

    #[repr(C)]
    pub struct Backend {
        pub header: Header,
        pub device: *mut c_void,
    }

    #[repr(C)]
    pub struct Version {
        pub header: Header,
        pub version: u32,
    }

    #[repr(C)]
    pub struct OverrideVersion {
        pub header: Header,
        pub id: u64,
    }

    #[repr(C)]
    pub struct GetVersions {
        pub header: Header,
        pub create_kind: u64,
        pub device: *mut c_void,
        pub count: *mut u64,
        pub ids: *mut u64,
        pub names: *mut *const std::ffi::c_char,
    }

    #[repr(C)]
    pub struct CreateFrameGeneration {
        pub header: Header,
        pub flags: u32,
        pub display_size: [u32; 2],
        pub max_render_size: [u32; 2],
        pub back_buffer_format: u32,
    }

    pub type Generate = unsafe extern "C" fn(*mut DispatchFrameGeneration, *mut c_void) -> u32;
    pub type PresentCallback = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;

    #[repr(C)]
    pub struct ConfigureFrameGeneration {
        pub header: Header,
        pub swap_chain: *mut c_void,
        pub present_callback: Option<PresentCallback>,
        pub present_callback_context: *mut c_void,
        pub generate: Option<Generate>,
        pub generate_context: *mut c_void,
        pub enabled: bool,
        pub allow_async: bool,
        pub hudless: Resource,
        pub flags: u32,
        pub only_generated: bool,
        pub rect: Rect,
        pub frame: u64,
    }

    /// What the swap chain asks the generation callback to record.
    #[repr(C)]
    pub struct DispatchFrameGeneration {
        pub header: Header,
        pub list: *mut c_void,
        pub present_color: Resource,
        pub outputs: [Resource; 4],
        pub generated: u32,
        pub reset: bool,
        pub transfer_function: u32,
        pub luminance: [f32; 2],
        pub rect: Rect,
        pub frame: u64,
    }

    /// The prepare pass, as the SDK first had it (no camera vectors).
    #[repr(C)]
    pub struct Prepare {
        pub header: Header,
        pub frame: u64,
        pub flags: u32,
        pub list: *mut c_void,
        pub render_size: [u32; 2],
        pub jitter: [f32; 2],
        pub motion_scale: [f32; 2],
        pub frame_time_ms: f32,
        pub reset: bool,
        pub near: f32,
        pub far: f32,
        pub fov: f32,
        pub meters: f32,
        pub depth: Resource,
        pub motion: Resource,
    }

    /// The prepare pass with the camera's position and axes.
    #[repr(C)]
    pub struct PrepareV2 {
        pub v1: Prepare,
        pub position: [f32; 3],
        pub up: [f32; 3],
        pub right: [f32; 3],
        pub forward: [f32; 3],
    }

    #[repr(C)]
    pub struct SwapChainForHwnd {
        pub header: Header,
        pub swap_chain: *mut *mut c_void,
        pub hwnd: *mut c_void,
        pub desc: *mut c_void,
        pub fullscreen: *mut c_void,
        pub factory: *mut c_void,
        pub queue: *mut c_void,
    }

    const _: () = assert!(size_of::<Resource>() == 48);
    const _: () = assert!(size_of::<CreateFrameGeneration>() == 40);
    const _: () = assert!(size_of::<ConfigureFrameGeneration>() == 144);
    const _: () = assert!(std::mem::offset_of!(ConfigureFrameGeneration, hudless) == 64);
    const _: () = assert!(std::mem::offset_of!(ConfigureFrameGeneration, rect) == 120);
    const _: () = assert!(std::mem::offset_of!(DispatchFrameGeneration, reset) == 268);
    const _: () = assert!(size_of::<DispatchFrameGeneration>() == 312);
    const _: () = assert!(std::mem::offset_of!(Prepare, list) == 32);
    const _: () = assert!(std::mem::offset_of!(Prepare, near) == 72);
    const _: () = assert!(std::mem::offset_of!(Prepare, depth) == 88);
    const _: () = assert!(size_of::<Prepare>() == 184);
    const _: () = assert!(size_of::<PrepareV2>() == 232);
    const _: () = assert!(size_of::<SwapChainForHwnd>() == 64);
}

pub use ffi::Resource;

type Create = unsafe extern "C" fn(*mut *mut c_void, *mut ffi::Header, *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
type Call = unsafe extern "C" fn(*mut *mut c_void, *mut ffi::Header) -> u32;

struct Api {
    _library: Library,
    create: Create,
    destroy: Destroy,
    configure: Call,
    dispatch: Call,
    provider: u64,
}

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference LoadLibraryExW returned.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

// SAFETY: a loaded module's code and its handle.
unsafe impl Send for Api {}
// SAFETY: as above.
unsafe impl Sync for Api {}

static API: OnceLock<Api> = OnceLock::new();

/// What this run's frame generation is, for the menu and the log.
fn load(path: &Path) -> Result<Api, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated full path; its own folder and System32 only.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!(
            "{DLL} did not load ({})",
            std::io::Error::last_os_error()
        ));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the API's exports, with its signatures.
    let (create, destroy, configure, query, dispatch) = unsafe {
        (
            std::mem::transmute::<*const c_void, Create>(find(c"ffxCreateContext")?),
            std::mem::transmute::<*const c_void, Destroy>(find(c"ffxDestroyContext")?),
            std::mem::transmute::<*const c_void, Call>(find(c"ffxConfigure")?),
            std::mem::transmute::<*const c_void, Call>(find(c"ffxQuery")?),
            std::mem::transmute::<*const c_void, Call>(find(c"ffxDispatch")?),
        )
    };
    let device = crate::host::host()
        .ok_or("there is no host GPU")?
        .device
        .clone();
    let offered = versions(query, &device);
    tracing::info!(
        offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
        "FidelityFX: frame generation versions the SDK offers this adapter"
    );

    let provider = choose(&offered)
        .map(|at| offered[at].clone())
        .ok_or("the SDK offers no FSR 3.1 frame generation provider for this adapter")?;
    tracing::info!(provider = %provider.1, "FidelityFX: selected frame generation provider");
    Ok(Api {
        _library: library,
        create,
        destroy,
        configure,
        dispatch,
        provider: provider.0,
    })
}

/// The frame generation versions offered for the device: ids and names.
fn versions(query: Call, device: &ID3D12Device) -> Vec<(u64, String)> {
    let mut count = 0u64;
    let mut q = ffi::GetVersions {
        header: ffi::Header::new(ffi::GET_VERSIONS),
        create_kind: ffi::CREATE_FRAMEGENERATION,
        device: device.as_raw(),
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a version query naming the host device.
    if unsafe { query(null_mut(), &mut q.header) } != ffi::OK || count == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u64; count as usize];
    let mut names = vec![null::<c_char>(); count as usize];
    (q.ids, q.names) = (ids.as_mut_ptr(), names.as_mut_ptr());
    // SAFETY: as above, with room for `count` entries.
    if unsafe { query(null_mut(), &mut q.header) } != ffi::OK {
        return Vec::new();
    }
    ids.into_iter()
        .zip(names)
        .take(count as usize)
        .filter(|(_, n)| !n.is_null())
        // SAFETY: NUL-terminated names the DLL keeps.
        .map(|(id, n)| {
            (
                id,
                unsafe { CStr::from_ptr(n) }.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// `3.1.6` → 6; any other version (`4.0.2`, `3.10.0`) → `None`.
fn fsr_3_1_patch(name: &str) -> Option<u32> {
    let name = name.trim();
    let name = match name.get(..3) {
        Some(head) if head.eq_ignore_ascii_case("fsr") => name[3..].trim_start(),
        _ => name,
    };
    let name = name.strip_prefix(['v', 'V']).unwrap_or(name);
    let patch = name.strip_prefix("3.1.")?;
    let digits = patch.len() - patch.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    patch[..digits].parse().ok()
}

/// The newest FSR 3.1 frame generation offered: it works from the depth and
/// motion vectors the upscaler has; FSR 4's wants the camera's position and
/// axes, which the title's upscaling does not give.
fn choose(offered: &[(u64, String)]) -> Option<usize> {
    offered
        .iter()
        .enumerate()
        .filter_map(|(at, (_, name))| fsr_3_1_patch(name).map(|patch| (patch, at)))
        .max_by_key(|&(patch, _)| patch)
        .map(|(_, at)| at)
}

/// The FFX surface format of a swap chain format.
fn surface_format(format: DXGI_FORMAT) -> Option<u32> {
    Some(match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        _ => return None,
    })
}

/// Frame generation's creation flags from the upscaler's (the same bits for
/// motion vectors at display resolution, jitter cancellation, inverted and
/// infinite depth) and the swap chain's format (scRGB is HDR).
fn create_flags(upscaler: u32, format: DXGI_FORMAT) -> u32 {
    let shared = ffi::DISPLAY_RESOLUTION_MOTION_VECTORS
        | ffi::MOTION_VECTORS_JITTER_CANCELLATION
        | ffi::DEPTH_INVERTED
        | ffi::DEPTH_INFINITE;
    let hdr = if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        ffi::HIGH_DYNAMIC_RANGE
    } else {
        0
    };
    (upscaler & shared) | hdr
}

/// What the upscaler bridge has for a prepare pass: the textures as it gave
/// them to the upscaler (host resources, the title's descriptions, FFX
/// states) and the dispatch's values.
pub struct PrepareInputs {
    pub depth: Resource,
    pub motion: Resource,
    pub render_size: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    /// Milliseconds.
    pub frame_time_ms: f32,
    pub reset: bool,
    pub near: f32,
    pub far: f32,
    /// Radians.
    pub fov: f32,
    pub meters: f32,
    /// The upscaler context's creation flags and largest render size.
    pub upscaler_flags: u32,
    pub max_render: [u32; 2],
}
/// What a frame generation context is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    display: (u32, u32),
    format: u32,
    flags: u32,
    max_render: [u32; 2],
}

fn create_generator(api: &Api, key: Key) -> Result<Generator, u32> {
    let device = crate::host::host().ok_or(ffi::NO_PROVIDER)?.device.clone();
    let attempt = |with_version: bool| -> Result<Generator, u32> {
        let mut version = ffi::Version {
            header: ffi::Header::new(ffi::CREATE_FRAMEGENERATION_VERSION),
            version: ffi::FRAMEGENERATION_VERSION,
        };
        let mut provider = ffi::OverrideVersion {
            header: ffi::Header {
                kind: ffi::OVERRIDE_VERSION,
                next: if with_version {
                    &raw mut version.header
                } else {
                    null_mut()
                },
            },
            id: api.provider,
        };
        let mut backend = ffi::Backend {
            header: ffi::Header {
                kind: ffi::BACKEND_DX12,
                next: &raw mut provider.header,
            },
            device: device.as_raw(),
        };
        let mut create = ffi::CreateFrameGeneration {
            header: ffi::Header::new(ffi::CREATE_FRAMEGENERATION),
            flags: key.flags,
            display_size: [key.display.0, key.display.1],
            max_render_size: key.max_render,
            back_buffer_format: key.format,
        };
        create.header.next = &raw mut backend.header;
        let handle = Box::new(std::cell::UnsafeCell::new(null_mut::<c_void>()));
        // SAFETY: a creation chain of live descriptions, read during the call.
        let code = serialized(|| unsafe { (api.create)(handle.get(), &mut create.header, null()) });
        if code != ffi::OK {
            serialized(|| destroy(api, handle.get()));
            return Err(code);
        }
        Ok(Generator {
            handle,
            key,
            reset: AtomicBool::new(false),
        })
    };
    let made = attempt(true).or_else(|code| {
        tracing::info!(
            code,
            "FidelityFX: frame generation refused its version description; asked again without"
        );
        attempt(false)
    })?;
    tracing::info!(
        display = ?key.display,
        max_render = ?key.max_render,
        format = key.format,
        flags = format_args!("{:#x}", key.flags),
        "FidelityFX: frame generation context made"
    );
    Ok(made)
}

/// Turns a context's generation off and takes the callback off it (the swap
/// chain then shows real frames only until another is configured).
fn quiet(api: &Api, swap_chain: usize, generator: &Generator) -> bool {
    let mut c = configuration(
        swap_chain,
        null_mut(),
        false,
        0,
        ffi::Rect {
            left: 0,
            top: 0,
            width: 0,
            height: 0,
        },
    );
    c.generate = None;
    // SAFETY: a configuration of a live context.
    check(
        "disable generation",
        serialized(|| unsafe { (api.configure)(generator.slot(), &mut c.header) }),
    )
}

/// `VICTORY_FRAMEGEN_DEBUG=1`: FFX's own debug view over each generated frame
/// (its motion vectors, what it holds for uncovered, the pictures it makes the
/// frame of) and marks where its history began anew.
fn debug_flags() -> u32 {
    const RESET_INDICATORS: u32 = 1 << 1;
    const DEBUG_VIEW: u32 = 1 << 2;
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("VICTORY_FRAMEGEN_DEBUG").is_some_and(|v| v == "1")) {
        RESET_INDICATORS | DEBUG_VIEW
    } else {
        0
    }
}

fn configuration(
    swap_chain: usize,
    context: *mut c_void,
    enabled: bool,
    frame: u64,
    rect: ffi::Rect,
) -> ffi::ConfigureFrameGeneration {
    ffi::ConfigureFrameGeneration {
        header: ffi::Header::new(ffi::CONFIGURE_FRAMEGENERATION),
        swap_chain: swap_chain as *mut c_void,
        present_callback: None,
        present_callback_context: null_mut(),
        generate: Some(generate),
        generate_context: context,
        enabled,
        allow_async: false,
        hudless: Resource::EMPTY,
        flags: debug_flags(),
        only_generated: false,
        rect,
        frame,
    }
}

/// The FFX swap chain and the resources its callbacks may still use.
pub(crate) struct Swap {
    handle: Box<*mut c_void>,
    active: Option<Arc<Generator>>,
    hudless: Option<ID3D12Resource>,
}

// SAFETY: the host presenter mutex protects calls on the swap chain context.
unsafe impl Send for Swap {}

impl Swap {
    /// Makes the swap chain through FFX in place of `CreateSwapChainForHwnd`;
    /// `None` (said why) leaves it to the caller.
    pub(crate) fn create(
        factory: &IDXGIFactory2,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
        queue: &ID3D12CommandQueue,
    ) -> Option<(Swap, IDXGISwapChain3)> {
        let api = API.get()?;
        if FAILED.load(Relaxed) {
            return None;
        }
        // SAFETY: this is a query of the live host queue.
        if unsafe { queue.GetDesc() }.Type != D3D12_COMMAND_LIST_TYPE_DIRECT {
            disable("the presentation queue is not direct");
            return None;
        }
        let mut desc = *desc;
        let attempt = |desc: &mut DXGI_SWAP_CHAIN_DESC1,
                       with_version: bool|
         -> Result<(Box<*mut c_void>, IDXGISwapChain4), u32> {
            let mut raw: *mut c_void = null_mut();
            let mut version = ffi::Version {
                header: ffi::Header::new(ffi::SWAPCHAIN_VERSION),
                version: ffi::SWAPCHAIN_DX12_VERSION,
            };
            let mut create = ffi::SwapChainForHwnd {
                header: ffi::Header::new(ffi::SWAPCHAIN_FOR_HWND),
                swap_chain: &mut raw,
                hwnd: hwnd.0,
                desc: (desc as *mut DXGI_SWAP_CHAIN_DESC1).cast(),
                fullscreen: null_mut(),
                factory: factory.as_raw(),
                queue: queue.as_raw(),
            };
            if with_version {
                create.header.next = &raw mut version.header;
            }
            let mut handle = Box::new(null_mut::<c_void>());
            // SAFETY: a creation chain of live descriptions; the swap chain
            // comes back with a reference that becomes ours.
            let code = unsafe { (api.create)(&mut *handle, &mut create.header, null()) };
            if code != ffi::OK || raw.is_null() {
                destroy(api, &mut *handle);
                if !raw.is_null() {
                    drop(unsafe { IDXGISwapChain4::from_raw(raw) });
                }
                return Err(if code == ffi::OK {
                    ffi::PARAMETER
                } else {
                    code
                });
            }
            // SAFETY: the DLL's IDXGISwapChain4, with its reference.
            Ok((handle, unsafe { IDXGISwapChain4::from_raw(raw) }))
        };

        let (mut handle, swap_chain) = match attempt(&mut desc, true).or_else(|code| {
            if legacy_descriptor(code) {
                attempt(&mut desc, false)
            } else {
                Err(code)
            }
        }) {
            Ok(made) => made,
            Err(code) => {
                disable(format!("swap chain creation returned code {code}"));
                return None;
            }
        };
        let swap_chain = match swap_chain.cast::<IDXGISwapChain3>() {
            Ok(swap_chain) => swap_chain,
            Err(error) => {
                destroy(api, &mut *handle);
                disable(format!("cannot get IDXGISwapChain3: {error}"));
                return None;
            }
        };
        let mut swap = Self {
            handle,
            active: None,
            hudless: None,
        };
        swap.pace();
        if FAILED.load(Relaxed) {
            return None;
        }
        swap.resized((desc.Width, desc.Height), desc.Format);
        Some((swap, swap_chain))
    }

    /// Applies Port Gellhorn's event waits if the launcher opts in.
    fn pace(&mut self) {
        if std::env::var("VICTORY_FG_FENCE_WAIT").as_deref() != Ok("1") {
            return;
        }
        static TUNING: PacingTuning = PacingTuning {
            safety_margin_ms: 0.1,
            variance_factor: 0.1,
            hybrid_spin: false,
            hybrid_spin_time: 2,
            wait_on_fence: true,
        };
        let mut set = PacingKey {
            header: ffi::Header::new(0x3_0008),
            key: 2,
            value: 0,
            ptr: &TUNING,
        };
        let api = API.get().unwrap();
        // SAFETY: the swap chain is live and the tuning has static storage.
        check("set fence waits", unsafe {
            (api.configure)(&mut *self.handle, &mut set.header)
        });
    }

    /// Stops new prepares and detaches the callback before resizing or exiting.
    pub(crate) fn resizing(&mut self, swap_chain: &IDXGISwapChain3) {
        {
            let mut state = state();
            *state = State::default();
        }
        self.quiet(swap_chain);
        if self.active.is_none() {
            self.hudless = None;
        }
    }

    pub(crate) fn resized(&mut self, size: (u32, u32), format: DXGI_FORMAT) {
        static NEXT_DISPLAY: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_DISPLAY.fetch_add(1, Relaxed);
        state().display = Some(Display { id, size, format });
    }

    fn quiet(&mut self, swap_chain: &IDXGISwapChain3) {
        let api = API.get().unwrap();
        let detached = self
            .active
            .as_ref()
            .is_none_or(|generator| quiet(api, swap_chain.as_raw() as usize, generator));
        let mut wait = ffi::Header::new(ffi::SWAPCHAIN_WAIT_FOR_PRESENTS);
        // The wait may join a callback, which takes the SDK call lock itself.
        let code = unsafe { (api.dispatch)(&mut *self.handle, &mut wait) };
        if check("wait for presents", code) && detached {
            self.active = None;
        }
    }

    /// Consumes only prepares from lists submitted since the previous present.
    pub(crate) fn before_present(
        &mut self,
        chain: &IDXGISwapChain3,
        size: (u32, u32),
        hudless: Resource,
    ) {
        let (pending, count) = state().take_pending();
        let Some(pending) = pending.filter(|_| !FAILED.load(Relaxed)) else {
            UNMATCHED.fetch_add(count.max(1), Relaxed);
            if self.active.is_some() {
                self.quiet(chain);
            }
            return;
        };
        let api = API.get().unwrap();
        let restart = self
            .active
            .as_ref()
            .is_none_or(|active| !Arc::ptr_eq(active, &pending.generator));
        if restart && self.active.is_some() {
            self.quiet(chain);
        }
        if FAILED.load(Relaxed) {
            UNMATCHED.fetch_add(count, Relaxed);
            return;
        }
        let generator = pending.generator;
        self.active = Some(generator.clone());
        let mut config = configuration(
            chain.as_raw() as usize,
            Arc::as_ptr(&generator).cast_mut().cast(),
            true,
            pending.id,
            ffi::Rect {
                left: 0,
                top: 0,
                width: size.0 as i32,
                height: size.1 as i32,
            },
        );
        config.hudless = hudless;
        let code = serialized(|| {
            generator.reset.store(restart || pending.reset, Relaxed);
            // SAFETY: the active Arc keeps the callback slot alive until the swap chain drains.
            unsafe { (api.configure)(generator.slot(), &mut config.header) }
        });
        if check("configure generation", code) {
            MATCHED.fetch_add(1, Relaxed);
            UNMATCHED.fetch_add(count.saturating_sub(1), Relaxed);
        } else {
            UNMATCHED.fetch_add(count, Relaxed);
            self.quiet(chain);
        }
    }

    /// 2026-12-04: Release the swap chain context before dropping the callback's last owner.
    pub(crate) fn shutdown(mut self, chain: &IDXGISwapChain3) {
        self.resizing(chain);
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        destroy(API.get().unwrap(), &mut *self.handle);
    }
}

#[repr(C)]
struct PacingKey {
    header: ffi::Header,
    key: u64,
    value: u64,
    ptr: *const PacingTuning,
}

#[repr(C)]
struct PacingTuning {
    safety_margin_ms: f32,
    variance_factor: f32,
    hybrid_spin: bool,
    hybrid_spin_time: u32,
    wait_on_fence: bool,
}

const _: () = assert!(size_of::<PacingKey>() == 40);
const _: () = assert!(std::mem::offset_of!(PacingTuning, wait_on_fence) == 16);

static FAILED: AtomicBool = AtomicBool::new(false);
static FAILURE: OnceLock<String> = OnceLock::new();
static GENERATED: AtomicU64 = AtomicU64::new(0);
static MATCHED: AtomicU64 = AtomicU64::new(0);
static UNMATCHED: AtomicU64 = AtomicU64::new(0);

/// 2026-12-04: Read the opt-in once, before title or presentation code runs.
pub fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("VICTORY_FSR_FRAMEGEN").as_deref() == Ok("1"))
}

/// Disables frame generation for the session and reports its first failure.
pub fn disable(reason: impl Into<String>) {
    FAILURE.get_or_init(|| {
        let reason = reason.into();
        FAILED.store(true, Relaxed);
        tracing::warn!(%reason, "frame generation (VICTORY_FSR_FRAMEGEN) disabled");
        reason
    });
}

/// Loads the generation DLL from the PC upscaler's folder.
pub fn use_dir(dir: &Path) {
    if asked() && !FAILED.load(Relaxed) && API.get().is_none() {
        match load(&dir.join(DLL)) {
            Ok(api) => {
                let _ = API.set(api);
            }
            Err(reason) => disable(format!("{}: {reason}", dir.join(DLL).display())),
        }
    }
}

/// Whether the upscaler bridge should pass its inputs to the prepare hook.
pub fn recording() -> bool {
    API.get().is_some() && !FAILED.load(Relaxed)
}

fn legacy_descriptor(code: u32) -> bool {
    matches!(code, ffi::UNKNOWN_DESCTYPE | ffi::NO_SUPPORT_NEW_DESCTYPE)
}

fn check(operation: &str, code: u32) -> bool {
    if code == ffi::OK {
        return true;
    }
    disable(format!("{operation} returned FFX code {code}"));
    false
}

fn destroy(api: &Api, slot: *mut *mut c_void) {
    // SAFETY: the owner is releasing its context after its users have finished.
    if !unsafe { *slot }.is_null() {
        check("destroy context", unsafe { (api.destroy)(slot, null()) });
    }
}

struct Generator {
    handle: Box<std::cell::UnsafeCell<*mut c_void>>,
    key: Key,
    reset: AtomicBool,
}

// SAFETY: calls that access the generator slot run under CALLS; its Arc
// owners keep it alive through list execution and swap chain callbacks.
unsafe impl Send for Generator {}
unsafe impl Sync for Generator {}

impl Generator {
    fn slot(&self) -> *mut *mut c_void {
        self.handle.get()
    }
}

impl Drop for Generator {
    fn drop(&mut self) {
        if let Some(api) = API.get() {
            serialized(|| destroy(api, self.slot()));
        }
    }
}

#[derive(Clone, Copy)]
struct Display {
    id: u64,
    size: (u32, u32),
    format: DXGI_FORMAT,
}

#[derive(Clone)]
pub(crate) struct Prepare {
    generator: Arc<Generator>,
    id: u64,
    reset: bool,
    display_id: u64,
}

#[derive(Default)]
struct State {
    display: Option<Display>,
    current: Option<Arc<Generator>>,
    pending: Option<Prepare>,
    submitted: u64,
    last_submitted: u64,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: Mutex<State> = Mutex::new(State {
        display: None,
        current: None,
        pending: None,
        submitted: 0,
        last_submitted: 0,
    });
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    /// 2026-12-04: Match in submission order because title lists record ahead.
    fn submitted(&mut self, prepare: &Prepare) {
        self.submitted += 1;
        // List replay or an old-size prepare must not interpolate a later frame.
        if prepare.id <= self.last_submitted
            || !self
                .display
                .is_some_and(|display| display.id == prepare.display_id)
        {
            return;
        }
        self.last_submitted = prepare.id;
        self.pending = Some(prepare.clone());
    }

    fn take_pending(&mut self) -> (Option<Prepare>, u64) {
        (self.pending.take(), std::mem::take(&mut self.submitted))
    }
}

pub(crate) fn submitted_prepare(prepare: &Prepare) {
    state().submitted(prepare);
}

/// A title present with no host picture must still consume pending prepares.
pub(crate) fn skipped_present() {
    if recording() {
        let (_, count) = state().take_pending();
        UNMATCHED.fetch_add(count, Relaxed);
    }
}

static CALLS: Mutex<()> = Mutex::new(());

fn serialized<R>(f: impl FnOnce() -> R) -> R {
    thread_local! {
        /// This thread holds [`CALLS`] (FFX calling back into us from inside
        /// a call of ours goes on without waiting for itself).
        static HOLDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if HOLDING.get() {
        return f();
    }
    let _one = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    HOLDING.set(true);
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            HOLDING.set(false);
        }
    }
    let _release = Release;
    f()
}

/// FFX's present asks for a generated frame: the title's reset goes with it,
/// then the dispatch on the context the callback was given, never beside
/// another call on it ([`CALLS`]).
unsafe extern "C" fn generate(
    params: *mut ffi::DispatchFrameGeneration,
    context: *mut c_void,
) -> u32 {
    if params.is_null() || context.is_null() {
        disable("invalid generation callback");
        return ffi::PARAMETER;
    }
    serialized(|| {
        // SAFETY: FFX provides this descriptor and Swap holds the callback's Arc.
        let (params, generator) = unsafe { (&mut *params, &*context.cast::<Generator>()) };
        if FAILED.load(Relaxed) {
            params.generated = 0;
            return ffi::OK;
        }
        params.reset |= generator.reset.swap(false, Relaxed);
        let api = API.get().unwrap();
        let code = unsafe { (api.dispatch)(generator.slot(), &mut params.header) };
        if check("generate frame", code) {
            GENERATED.fetch_add(u64::from(params.generated), Relaxed);
        } else {
            params.generated = 0;
        }
        ffi::OK
    })
}

/// Records the prepare pass on the same direct list as the PC upscaler.
pub fn prepare(list: &crate::external::Recording<'_>, inputs: &PrepareInputs) {
    let Some(api) = API.get().filter(|_| !FAILED.load(Relaxed)) else {
        return;
    };
    let mut state = state();
    let Some(display) = state.display else { return };
    let Some(format) = surface_format(display.format) else {
        disable(format!(
            "unsupported swap chain format {}",
            display.format.0
        ));
        return;
    };
    let key = Key {
        display: display.size,
        format,
        flags: create_flags(inputs.upscaler_flags, display.format),
        max_render: inputs.max_render,
    };
    if state.current.as_ref().is_none_or(|g| g.key != key) {
        match create_generator(api, key) {
            Ok(g) => state.current = Some(Arc::new(g)),
            Err(code) => {
                check("create frame generation context", code);
                return;
            }
        }
    }
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Relaxed);
    let generator = state.current.as_ref().unwrap().clone();
    let mut prepare = ffi::Prepare {
        header: ffi::Header::new(ffi::PREPARE),
        frame: id,
        flags: 0,
        list: list.commands().as_raw(),
        render_size: inputs.render_size,
        jitter: inputs.jitter,
        motion_scale: inputs.motion_scale,
        frame_time_ms: inputs.frame_time_ms,
        reset: inputs.reset,
        near: inputs.near,
        far: inputs.far,
        fov: inputs.fov,
        meters: inputs.meters,
        depth: inputs.depth,
        motion: inputs.motion,
    };
    // Hold the context even if FFX fails after recording some commands.
    let code = serialized(|| {
        static PREPARE_V2: AtomicBool = AtomicBool::new(false);
        if !PREPARE_V2.load(Relaxed) {
            let code = unsafe { (api.dispatch)(generator.slot(), &mut prepare.header) };
            if !legacy_descriptor(code) {
                return code;
            }
            PREPARE_V2.store(true, Relaxed);
        }
        prepare.header.kind = ffi::PREPARE_V2;
        let mut prepare = ffi::PrepareV2 {
            v1: prepare,
            position: [0.0; 3],
            up: [0.0, 1.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 0.0, 1.0],
        };
        // The title API supplies no camera position or axes.
        unsafe { (api.dispatch)(generator.slot(), &mut prepare.v1.header) }
    });
    let id = if check("record prepare", code) { id } else { 0 };
    drop(state);
    list.prepared(Prepare {
        generator,
        id,
        reset: inputs.reset,
        display_id: display.id,
    });
}

/// Takes frame generation counters for the existing frame-rate line.
pub(crate) fn frame_line(real: u32, seconds: f64) -> (String, Option<f64>) {
    if !asked() {
        return (String::new(), None);
    }
    let generated = GENERATED.swap(0, Relaxed);
    let presented = u64::from(real) + generated;
    let matched = MATCHED.swap(0, Relaxed);
    let unmatched = UNMATCHED.swap(0, Relaxed);
    let fallback = FAILURE
        .get()
        .map(String::as_str)
        .or((unmatched > 0).then_some("no usable submitted prepare for some presents"))
        .map_or(String::new(), |reason| {
            format!(", falling back because {reason}")
        });
    (
        format!(
            "; frame generation (VICTORY_FSR_FRAMEGEN): {generated} generated, {presented} presented (estimated), prepares {matched} matched/{unmatched} unmatched{fallback}"
        ),
        Some(presented as f64 / seconds),
    )
}

/// Drains the frame generation presenter before title shutdown.
pub fn shutdown() {
    if asked() {
        crate::host::shutdown_framegen();
    }
}

impl Swap {
    /// 2026-12-04: Series S puts the interface on a second plane. Copy the
    /// compatible base plane before composition so FFX has scene colour alone.
    pub(crate) fn copy_base_plane(
        &mut self,
        device: &ID3D12Device,
        list: &crate::host::HostList,
        base: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        format: DXGI_FORMAT,
    ) -> Resource {
        static ON: OnceLock<bool> = OnceLock::new();
        if !recording()
            || !*ON.get_or_init(|| {
                std::env::var_os("VICTORY_FRAMEGEN_HUDLESS").is_none_or(|v| v != "0")
            })
            || state().pending.is_none()
        {
            return Resource::EMPTY;
        }
        // SAFETY: a query of the live base plane.
        let desc = unsafe { base.GetDesc() };
        let Some(ffx_format) = surface_format(format) else {
            return Resource::EMPTY;
        };
        if format != DXGI_FORMAT_R8G8B8A8_UNORM
            || !matches!(
                desc.Format,
                DXGI_FORMAT_R8G8B8A8_TYPELESS
                    | DXGI_FORMAT_R8G8B8A8_UNORM
                    | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            )
            || desc.MipLevels != 1
            || desc.DepthOrArraySize != 1
            || desc.SampleDesc.Count != 1
        {
            return Resource::EMPTY;
        }
        const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0,
        );
        if self.hudless.is_none() {
            let target = D3D12_RESOURCE_DESC {
                Format: format,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..desc
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
                ..Default::default()
            };
            // SAFETY: allocate a compatible single-sample texture owned by the presenter.
            let made = unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &target,
                    READ,
                    None,
                    &mut self.hudless,
                )
            };
            if let Err(error) = made {
                static WARNED: std::sync::Once = std::sync::Once::new();
                WARNED.call_once(|| tracing::warn!(%error, "frame generation could not copy the Series S base display plane"));
                return Resource::EMPTY;
            }
        }
        let Some(target) = self.hudless.as_ref() else {
            return Resource::EMPTY;
        };
        list.keep(target);
        let transition = crate::host::transition;
        let copy = &list.list;
        // SAFETY: compatible formats and extents; leave both textures in their original states.
        unsafe {
            if before != D3D12_RESOURCE_STATE_COPY_SOURCE {
                copy.ResourceBarrier(&[transition(base, before, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            copy.ResourceBarrier(&[transition(target, READ, D3D12_RESOURCE_STATE_COPY_DEST)]);
            copy.CopyResource(target, base);
            copy.ResourceBarrier(&[transition(target, D3D12_RESOURCE_STATE_COPY_DEST, READ)]);
            if before != D3D12_RESOURCE_STATE_COPY_SOURCE {
                copy.ResourceBarrier(&[transition(base, D3D12_RESOURCE_STATE_COPY_SOURCE, before)]);
            }
        }
        Resource {
            resource: target.as_raw(),
            description: [
                ffi::TEXTURE_2D,
                ffx_format,
                desc.Width as u32,
                desc.Height,
                1,
                1,
                0,
                0,
            ],
            state: ffi::STATE_PIXEL_COMPUTE_READ,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prepare recorded ahead belongs to the present after submission,
    /// and replaying the same list must never match a second present.
    #[test]
    fn prepare_matches_once_and_does_not_cross_resize() {
        let mut state = State::default();
        let generator = Arc::new(Generator {
            handle: Box::new(std::cell::UnsafeCell::new(null_mut())),
            key: Key {
                display: (1920, 1080),
                format: 10,
                flags: 0,
                max_render: [1280, 720],
            },
            reset: AtomicBool::new(false),
        });
        let mut prepare = Prepare {
            generator,
            id: 1,
            reset: false,
            display_id: 1,
        };
        state.display = Some(Display {
            id: 1,
            size: (1920, 1080),
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
        });
        assert!(state.take_pending().0.is_none());
        state.submitted(&prepare);
        assert_eq!(state.take_pending().0.unwrap().id, 1);
        state.submitted(&prepare);
        let (pending, count) = state.take_pending();
        assert!(pending.is_none());
        assert_eq!(count, 1);
        state.display.as_mut().unwrap().id = 2;
        prepare.id = 2;
        state.submitted(&prepare);
        assert!(state.take_pending().0.is_none());
        prepare.display_id = 2;
        state.submitted(&prepare);
        assert_eq!(state.take_pending().0.unwrap().id, 2);
    }
}
