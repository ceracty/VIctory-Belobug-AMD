# Starts the title with the settings this fork is played with (README.md, "How to run it").
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -Fsr4K        PC FidelityFX 4.1.2 at 3840x2160 (quality, balanced or performance)
# -Build        target\diag (the default, the build all measurements are of) or target\release
# -LowMemory    for PCs with 16 GB of RAM or cards with 8 GB: the Series S profile (about 5 GB less
#               title memory), the memory budgets on, caps on copies of title memory, card copies
#               of buffers and idle host lists. Slower in places; values can still be set with -More
# -LowEnd       -LowMemory and more for 16 GB of RAM and 8 GB cards: textures at most 512 (256 near
#               the card's budget) and let go sooner, the card kept under 85 % of its budget, title
#               copies backing off when the PC's memory shared with the card runs short, upload
#               memory held to 1 GB. A blurrier picture; for PCs that page without it.
#               VICTORY_UPLOAD_BUDGET_MB, VICTORY_VRAM_LOW and VICTORY_HEAP_TRIM: at most two of them
#               at once (with -More too) while they are untested in the game
# -Console      series-x (the default) or series-s (the default with -LowMemory or -LowEnd)
# -More         Series S frame generation uses @{VICTORY_FSR_FRAMEGEN='1'; VICTORY_FSR_VERSION='3'}
#               with both PC FidelityFX DLLs in VICTORY_FIDELITYFX_DIR or [paths].fidelityfx_dir.
# -More         other settings: -More @{VICTORY_PANEL='1'}
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$Safe,
    [switch]$RayTracing,
    [switch]$LowMemory,
    [switch]$LowEnd,
    [ValidateSet('series-x', 'series-s')][string]$Console,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Fsr4K,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [hashtable]$More = @{}
)
$settings = @{
    VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'
    VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'
    VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'
    VICTORY_SHOW_AFTER = '1'; VICTORY_AMBIENT = '0.8'; VICTORY_D3D12_DRED = 'light'
}
if ($Safe) {
    $settings.VICTORY_UNDER_WIDE = '0'; $settings.VICTORY_LAND_ECHO = '0'
} else {
    $settings.VICTORY_THIN = '1'; $settings.VICTORY_JOIN_PARTS = '8'; $settings.VICTORY_UPLOAD_AHEAD = '1'
}
# Ray tracing needs the preparation passes in rt_work_off_hashes.txt.
# Leave VICTORY_SKIP_PIPELINES unset when launching with ray tracing.
if ($RayTracing) { $settings.VICTORY_BVH_BUILDER = '1' }
if ($LowEnd) { $LowMemory = $true }
if (-not $Console) { $Console = if ($LowMemory) { 'series-s' } else { 'series-x' } }
if ($LowMemory) {
    # Budgets (crates\victory-gpu\src\residency.rs): texture prefetch and idle upload storage
    # held back under pressure, freed memory let go sooner.
    $settings.VICTORY_RESIDENCY = '1'; $settings.VICTORY_RESIDENCY_LIMITED = '1'
    # Copies of title memory (shadow.rs, window_budget): at most 2 GB while RAM is short.
    $settings.VICTORY_WINDOW_BUDGET_MB = '2048'
    # Card copies of title buffers (shadow.rs, card_limits): from 1 MB up, at most 768 MB of
    # VRAM (up to twice that with the "before" twins of copies shaders write). With the 8 GB cards' default (16 MB up, 512 MB) the CPU compared and snapshotted
    # ~230 MB of buffers 1-16 MB a frame (run 2026-11-27-0752-rua-B-low, RTX 4070 Laptop, 16 GB),
    # in RAM that was being paged; the card hashes them instead, in the ~1.6 GB of VRAM left free.
    $settings.VICTORY_CARD_BUFFERS_MIN_MB = '1'; $settings.VICTORY_CARD_BUFFERS_MB = '768'
    # Idle host lists (list.rs, idle_most): 256 instead of 512. With allocators of their own 96
    # were kept (~500 KB each); on shared ones (below) an idle list keeps ~25-50 KB, and 96 were
    # too few: ~200 lists a frame, ~70 made new and as many thrown away every frame (run
    # 2026-11-29-172448, RTX 4070 Laptop, 16 GB: 103,451 lists made in five minutes).
    $settings.VICTORY_LIST_IDLE_MOST = '256'
    # Command allocators shared by host lists (host\alloc.rs): ~500 KB each on an RTX 4070
    # Laptop, 25 KB a list on a shared one; 8 lists to a shared one, not 32: each list recorded
    # holds ~207 KB of driver memory counted as the card's use of the PC's memory until its
    # allocator is reset, and the driver keeps that pool at its highest (tests\allocator_wc.rs).
    $settings.VICTORY_SHARED_ALLOCATORS = '1'; $settings.VICTORY_SHARED_ALLOCATOR_LISTS = '8'
    # The card's memory kept for render targets not made yet (resource.rs, targets_room_kept):
    # 3 GB was measured with the Series X profile; with the Series S one they are ~1.4 GB, and the
    # ~1.7 GB kept for nothing held the texture queue back (run 2026-11-29-175015: 15,672 textures
    # waiting, seen as black).
    if ($Console -eq 'series-s') { $settings.VICTORY_CARD_ROOM_FOR_TARGETS_MB = '1536' }
    # The book of what our memory is, kept with device-removed data (book.rs): 50,000 entries of
    # what is gone instead of 400,000, each with its name and notes.
    $settings.VICTORY_BOOK_GONE = '50000'
    # Textures sent ahead keep up to 96 MB of upload memory of their own.
    $settings.Remove('VICTORY_UPLOAD_AHEAD')
}
if ($LowEnd) {
    # Textures and the card (lowvram.rs): at most 512 a side (256 from the line), the card kept
    # under 85 % of its budget, idle copies, empty blocks and staging let go sooner. (75 % with
    # the room kept for render targets held the texture queue back at ~72 % of the card: textures
    # waiting, seen as black, run 2026-11-29-175015.)
    $settings.VICTORY_VRAM_LOW = '1'; $settings.VICTORY_VRAM_LOW_PERCENT = '85'
    # Windows of title memory in the card's memory, filled through the bus (shadow.rs,
    # window_mapped_for): up to 1.5 GB, still only while the card is under 80 % of its budget
    # with the room kept for render targets not made yet counted as used. (1.5 GB filled the
    # card on a 16 GB PC with textures unbounded and no room kept, run 2026-11-27-0810.)
    $settings.VICTORY_WINDOWS_BAR_MB = '1536'
    # Copies of title memory and texture uploads back off as the PC's memory shared with the
    # card nears its budget (residency.rs).
    $settings.VICTORY_GPU_SHARED_PRESSURE = '1'
    # The process heaps' trims (heaptrim.rs, VICTORY_HEAP_TRIM) are left out: at most two of the
    # three new cuts at once (below) while they are untested in the game; these two save the most.
    # Upload memory (upbudget.rs): 512 MB of staging blocks (fullest first, nearly empty ones
    # drained), 256 MB of idle send memory, 128 MB of idle list scratch.
    $settings.VICTORY_UPLOAD_BUDGET_MB = '1024'
}
if ($Fsr4K) { $settings.VICTORY_FSR_4K = $Fsr4K.ToLowerInvariant() }
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
# The three low-memory cuts of 2026-11-29 were written apart and are not yet tried in the game:
# at most two at once, so a failure points at a known pair. ('0' or empty is off for each.)
$cuts = @('VICTORY_UPLOAD_BUDGET_MB', 'VICTORY_VRAM_LOW', 'VICTORY_HEAP_TRIM') |
    Where-Object { $settings.Contains($_) -and "$($settings[$_])".Trim() -notin '', '0' }
if ($cuts.Count -gt 2) {
    Write-Host "$($cuts -join ', '): at most two of these at once. Leave one out."; exit 1
}

$victory = Join-Path $PSScriptRoot "..\target\$Build\victory.exe"
if (-not (Test-Path $victory)) { Write-Host "No $victory. Build it first (README.md)."; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "No $Exe."; exit 1 }
# (Other settings left over in this window go; where your files are stays.)
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR'
$inherited = @(Get-ChildItem Env:VICTORY_* | Where-Object { $_.Name -notin $paths })
foreach ($entry in $inherited) { Remove-Item "Env:$($entry.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$discarded = $inherited | Where-Object {
    $_.Name -notin $More.Keys -and -not $_.Value.Equals([Environment]::GetEnvironmentVariable($_.Name))
} | Sort-Object Name
if ($discarded) {
    Write-Host "Discarded inherited values for $($discarded.Name -join ', '). Use -More to pass them explicitly."
}
$Exe = (Resolve-Path $Exe).Path
Push-Location (Join-Path $PSScriptRoot '..')   # victory.toml is looked for here
try { & $victory run $Exe --execute --console $Console } finally { Pop-Location }
