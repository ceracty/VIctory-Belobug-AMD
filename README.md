# VIctory — Ceracty's 16 GB fork

A fork of [VIctory](https://github.com/Marvisak/VIctory) (through
[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)),
a compatibility layer that runs an Xbox Series title natively on Windows from
files the user supplies. **This branch is about PCs with 16 GB of RAM and 8 GB
of VRAM**, where the title used to page itself to death in the open world.

**This repository contains no game files, keys, shader dumps or executables of
the game, and links to none.** You need your own copy. It is not affiliated
with or endorsed by the game's developer or publisher.

## Results (self-reported)

One machine: Windows 11, Intel i7-14700HX, **16 GB RAM**, **RTX 4070 Laptop
8 GB** (hybrid with Intel UHD), Series S profile, 1080p output, ray tracing
off, the launcher's defaults, optimized (`--release`) build.

| | Before this branch | Now (rendered) | Now, with frame generation (shown) |
|---|---|---|---|
| Prologue / light scenes (< 3,000 draws) | 6-15 fps | 14-17 fps | ~28-34 fps |
| Open world, 3,000-5,000 draws | 0-4 fps | 11-13 fps | ~22-27 fps |
| Open world, heavy (5,000+ draws) | 0-4 fps | ~10-11 fps | ~20-22 fps (estimated: 2x rendered) |
| Open world, worst 10% | ~0.1-0.3 fps | ~5-8 fps | |
| Disk reads for paging in the world | 20,000-100,000 /s | ~2,000-9,000 /s | |
| The card's use of the PC's RAM | 6.6 GB | 4.7 GB | |

Frame generation (optional, AMD FSR 3.1) gives one generated frame for every
rendered one: in the first measured run every rendered frame had its pair. With
10-17 rendered fps the generated frames show some ghosting on fast motion (AMD
recommends about 60 rendered fps), and input still follows the rendered rate.
The open world is now bound by the card, no longer by paging: in gameplay it
is busy 90-95% of each frame (the emulator's own clock of what it has queued),
and the CPU side waits 30-55 ms a frame for it.

## What this branch changes

- **Sparse windows** (`VICTORY_SPARSE_WINDOWS=1`): the host copies of title
  memory that shaders read (4 MiB windows) are reserved buffers whose 64 KiB
  tiles exist only where the title has committed pages. A census found 57% of
  those copies were holes; on a 16 GB PC that was the paging.
- **Memory budgets for 16 GB / 8 GB** (`VICTORY_VRAM_LOW`, upload and window
  budgets, shared command allocators, room kept for render targets).
- **Less waiting**: pipelines (`VICTORY_PIPELINE_WAIT_MS=50`) and texture
  staging (`VICTORY_TEXTURE_STAGE_MS=16`) no longer stall list translation for
  hundreds of ms a frame in the open world.
- **Translation and GPU work**: a per-thread view cache and fewer locks
  (`VICTORY_VIEW_CACHE`, `VICTORY_LESS_LOCKS`), exact copies of read-only views
  on slabs in VRAM (`VICTORY_EXACT_SLAB`, `VICTORY_SLAB_VRAM`), unwatched
  memory compared instead of copied whole, joined barriers.
- **Frame generation, optional** (`VICTORY_FSR_FRAMEGEN=1`): AMD FSR 3.1 on
  the Series S profile, the title's FSR calls served by the PC upscaler, a
  prepare pass matched to each present, the interface plane kept out of the
  generated frames. Ported from [ReVIctory](https://github.com/ReTerryDavis/ReVIctory)
  925ac0a with [Port Gellhorn](https://github.com/luannzin/port-gellhorn)'s
  Series S fixes.
- **Ray-tracing preparation left out** (`VICTORY_SKIP_PIPELINES` with
  `scripts\rt_work_off_hashes.txt`, now in release builds too): 43 shaders that
  only prepare for ray tracing, which stays off. List by Dathinel
  (victory-4gb) via codec-d/cool_fox and
  [wardevsa/victory-pc-layer](https://github.com/wardevsa/victory-pc-layer).
- **Textures hashed at most once a frame** (`VICTORY_TEXTURE_ONCE_A_FRAME=1`)
  and a cheaper `card_dirty`, from wardevsa/victory-pc-layer.
- **A launcher** (`play\Jogar.cmd`) with all of the above as defaults, the
  game's own graphics settings in groups, a safe mode, and an optional
  diagnostics build with the HUD (F3).
- Diagnostics behind switches (off by default): GPU time per pass and per
  shader, a census of window backing. Experiments that did not pay off on this
  laptop stay in the code, off: `VICTORY_SPARSE_BAR`, `VICTORY_SPARSE_CARD`.

## How to run it

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6, mesh shaders and tiled resources tier 2, Rust (the toolchain is
pinned), the MSVC build tools, and your own copy of the title.

```powershell
git clone -b ceracty-16gb https://github.com/ceracty/VIctory-Belobug-AMD
cd VIctory-Belobug-AMD
cargo build --locked --release -p victory
play\Jogar.cmd
```

In the launcher, pick your copy's `game_scarlett_master.exe` with
**Procurar...** and press **Jogar**. Close other programs first: every free
GB of RAM shows. For the HUD (F3) and detailed numbers in the log, also build
`cargo build --locked --profile diag -p victory --features diagnostics` and
tick **Build de diagnóstico**. If something goes wrong, try **Modo seguro**.

For frame generation, put AMD's signed `amd_fidelityfx_upscaler_dx12.dll` and
`amd_fidelityfx_framegeneration_dx12.dll` from the
[FidelityFX SDK 2.4.0](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin)
in `C:\victory-data\fidelityfx`; the launcher's **Geração de quadros FSR 3.1**
option turns it on only when both are there.

### Em português

Compile com `cargo build --locked --release -p victory`, abra `play\Jogar.cmd`,
escolha o `game_scarlett_master.exe` da sua cópia em **Procurar...** e clique em
**Jogar**. Feche navegador e outros programas antes: cada GB de RAM livre ajuda.
Para a geração de quadros (dobra os fps mostrados, com algum "fantasma" em
movimento rápido), coloque as duas DLLs da AMD acima em
`C:\victory-data\fidelityfx`. Nenhum arquivo do jogo vem com este repositório.

---

The rest of this README is the upstream branch's own notes, kept as they were.

## The goal

**A stable 30 fps or more without ray tracing, then as high a frame rate and as
low frame times as the PC allows**, on an AMD RX 7900 XTX first and on PCs with
32 GB (later 16 GB) of RAM.

The way there is **porting, not emulating**: patching the title's renderer so it
behaves the way a PC renderer does, rather than having the layer watch and copy
the console's shared memory every frame. Shaders are translated ahead of time
into a versioned store that is kept between builds. Ray tracing stays optional
and off by default. The picture comes after the frame rate: texture pop-in and
lighting that is too bright or too dark when walking indoors are next in line.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## Where it stands (2026-11-26)

Tested on one machine only: Windows 11, Intel i9-12900K, 64 GB RAM, Radeon
RX 7900 XTX, ray tracing off.

| | |
|---|---|
| City street, Series S profile, renderer patches 1, 2, 5, 6 and 7 on | about 45 ms a frame (about 22 fps, 44.9 ms in run merge-5) |
| Same, patches 1, 2, 5 and 6 | 45.6 ms, p95 47 ms |
| Same, patches 1, 2 and 5 | 47.3 ms (about 21 fps), p95 49 ms |
| Series X profile, patches 1+2 | about 53 ms (about 19 fps) |
| Same scene before the patches | 57-75 ms (13-17 fps) |
| Shaders the title uses that translate | all of them (25,790 of 25,985; the rest are unused geometry shaders) |
| Memory | about 30 GB of private memory, 10.5 GB of VRAM: **64 GB of RAM recommended** for now |

It started at 280 ms a frame in the same scenes three days earlier. What sets
the frame now is the one thread that submits the title's work to the card
(about 40 ms); the card itself needs about 36 ms and now waits about 7 ms a frame with nothing queued.

### Renderer patches (off by default while they are tested)

| Switch | What it does |
|---|---|
| `VICTORY_PORT_CONSTANTS=1` | The title's 174 MB constants heap is read by the card where the title writes it: no uploads, no fills |
| `VICTORY_PORT_DESCRIPTORS=1` | The title's descriptor-table stores are patched (byte-checked) to report the slots they write, instead of a scan of ~600,000 slots a frame |
| `VICTORY_PORT_CBV=1` | Translated shaders read constant buffers in place as raw bytes (~22,000 fills a frame to none; -4.7 ms) |
| `VICTORY_PORT_GUARD=1` | The write guards' lock is shared by faults and refreshes, with a claim per 64 KiB block; the submission's planning runs beside it (title threads' waits 29 ms to ~2 ms a frame; -2 ms) |
| `VICTORY_PORT_JOURNAL=1` | The heaps' records are asked for at the title's submit, and the journal's notes are split into 64 parts with locks of their own (the submit thread's waits ~5 ms + 1 ms to ~0.3 ms; -1 to -3 ms) |

### Other switches

| Switch | What it does |
|---|---|
| `--console series-s` | The Series S profile: 1080p output, about 5 ms faster, a softer picture |
| `VICTORY_OUTPUT=1920x1080` | The title renders to that output size itself (Series X profile; about 16 ms less card time) |
| `VICTORY_FRAME_INTERVAL_MS=16.667` | Lets the title go above 30 fps (menus and videos reach 60; the game's clock stays right) |
| `VICTORY_AMBIENT_SETTLE` | How fast light settles after walking indoors (on by default, `250,3`; `0` turns it off) |
| `VICTORY_TEXTURE_STORE=1` | Converted textures kept between runs (about 8 ms a frame for now: off) |

What is known to be wrong:

- Trees, signs and far objects flicker in the distance in some places.
- Lighting is too bright or too dark after walking indoors, until the title has
  run for a while; rooms with little direct light are too dark without `-RayTracing`.
- Textures of what just came into view appear late while the title streams.
- The first run of a new build stutters while the driver makes pipelines
  (`victory warm` makes them ahead).
- Recording a frame in the world makes the title's own watchdog end it.

## How to run it

You need Windows 10/11 x64, a CPU with AVX2, a Direct3D 12 GPU with shader
model 6.6 and mesh shaders, Rust (the toolchain is pinned), the MSVC build
tools, and your own dump of the title.

```powershell
git clone https://github.com/avatarmanz/VIctory-7900XTX
cd VIctory-7900XTX
copy victory.example.toml victory.toml      # then set your paths, outside this folder
cargo build --locked --profile diag -p victory --features diagnostics
scripts\play.ps1 -Exe <path of your copy's executable>
```

`scripts\play.ps1 -Safe` leaves out the newest, faster ways; try it first when
something is wrong. `-RayTracing` turns the title's ray-traced indirect light on.
`-LowMemory` is for PCs with 16 GB of RAM or cards with 8 GB: the Series S
profile, the memory budgets on, and caps on copies of title memory (2 GB while
RAM is short), card copies of buffers from 1 MB up (768 MB) and idle host
lists (96). On an RTX 4070 Laptop with 16 GB the first try ran at 1-11 fps:
21 GB private with 2-5 GB of it in memory, the rest paged.

For PC FSR 4.1.2, set `[paths].fidelityfx_dir` in `victory.toml` or
`VICTORY_FIDELITYFX_DIR` to the folder containing AMD's signed
`amd_fidelityfx_upscaler_dx12.dll`. Use the DirectX 12 upscaler in
`Kits/FidelityFX/signedbin`. [AMD FSR SDK 2.4.0](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin)

`scripts\play.ps1 -Exe <path> -Fsr4K quality` selects 2560×1440 input for
the retail 1.0.2.1 Series X 4K SDR profile. `balanced` selects 2258×1270
and `performance` selects 1920×1080. All three output 3840×2160. With
`victory run` directly, set `VICTORY_FSR_4K` to the preset name.
The log reports the provider at context creation and the actual input and
output sizes at the first successful temporal dispatch. The title profile
and PC FidelityFX bridge were ported from [DexNom/VIctory](https://github.com/DexNom/VIctory/commit/ab34a8b21477c94da2a6cf07249138e8bc84602e).

On a hybrid-graphics PC, the runtime and offline pipeline checks prefer a
high-performance adapter with Shader Model 6.6. The runtime logs its adapter
name, PCI vendor and device IDs, and dedicated VRAM. Set
`VICTORY_D3D12_ADAPTER` to a zero-based DXGI index or part of the adapter's
name to select it explicitly. With the launcher, pass
`-More @{VICTORY_D3D12_ADAPTER='NVIDIA'}`.

Before the first run, ahead of time (both can be stopped and go on later):

```powershell
target\diag\victory.exe shaders <the shader archives>   # every shader translated, minutes
target\diag\victory.exe warm --used                     # pipelines earlier runs drew with, for a new driver or build
```

Commands, debugging switches and upstream's own description:
[docs/README-fxceless.md](docs/README-fxceless.md). Every `VICTORY_...` switch is
described in a comment where it is read.

## What is different here

In short; the reasons and the measurements are in [docs/findings.md](docs/findings.md).

- **List calls are written down, not carried out, on the title's threads**
  (`VICTORY_THIN`): eight threads of ours translate them.
- **Submissions are prepared by a thread of ours and joined**
  (`VICTORY_ASYNC_SUBMIT`, `VICTORY_JOIN_PARTS`), with what can be spread over
  threads spread: refreshes, compares (AVX2), descriptor records, landings.
- **What shaders wrote comes back beside the write guards**, by the dwords that
  changed, on a thread of its own (`VICTORY_RELAY`, `VICTORY_LAND`).
- **Buffer fills that need bytes still on the card are done on the card**
  (`VICTORY_CARD_STEPS`) instead of waiting for it.
- **The title's writes are caught more cheaply**: one view opened at a fault,
  blocks that rest, places in the title's code that look before they write.
- **Textures go up on a copy queue of their own** and a slot shows one only after
  its upload ran, which also ended a device loss that came every 15 minutes or so.
- **Boats float**: textures that shaders write and the title's CPU reads go back
  to title memory (from fxceless and Geckomacabre, on by default here).
- **Frame record and replay** with per-pass times and shader variants compared
  turn by turn ([docs/replay.md](docs/replay.md)).

## Credits

This is a tree of other people's work with more on top. The history is kept, and
commits taken from elsewhere name the commit and its author.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**: the fork
  this one started from, and the people whose pull requests it carries.
- **[DexNom/VIctory](https://github.com/DexNom/VIctory)**: ray tracing fixes,
  cube gradients, sparse textures.
- **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**:
  the ambient light idea, pipeline workers, and work by romainhedouin.
- **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**.
- **[myokex/victory-amd](https://github.com/myokex/victory-amd)**: the guard over
  every view of a page (with Spexivus, joroyt and tightfall), and Joshua Odom's
  reads into title memory.
- **Geckomacabre** and **cxy0072019-sketch**: the texture read-back.
- **[ReTerryDavis/ReVIctory](https://github.com/ReTerryDavis/ReVIctory)** (925ac0a):
  the FSR 3.1 frame generation.
- **[luannzin/port-gellhorn](https://github.com/luannzin/port-gellhorn)**: its Series S
  frame-generation fixes (the HUD-less base plane, the fence waits).
- **[wardevsa/victory-pc-layer](https://github.com/wardevsa/victory-pc-layer)**: textures
  hashed once a frame, the cheaper `card_dirty`, and the port of the ray-tracing list.
- **Dathinel** (victory-4gb), through **codec-d / cool_fox**: the list of ray-tracing
  preparation shaders.
- **[XCL](https://github.com/ivall/xcl)** (GPL-2.0-only) was read for how the same
  title behaves under another layer; no code of it is here.
- This fork's changes were made with [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory. See [LICENSE](LICENSE); the one file that is not
covered is named in [docs/asset-policy.md](docs/asset-policy.md).
