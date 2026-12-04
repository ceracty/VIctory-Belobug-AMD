# VIctory Launcher (Ceracty) - modo 16 GB de RAM / 8 GB de VRAM.
# Medido em: i7-14700HX, 16 GB de RAM, RTX 4070 Laptop 8 GB (híbrida com Intel UHD), Windows 11.
# Só existe a configuração de pouca memória: é nela que o trabalho está sendo feito.
# Abra com play\Jogar.cmd (dois cliques) ou:
#   powershell -STA -ExecutionPolicy Bypass -File play\VIctory-Launcher.ps1
# Nenhum arquivo do jogo vem com este repositório: escolha o executável da sua própria cópia.
$repo = Split-Path $PSScriptRoot -Parent
$settingsFile = Join-Path $PSScriptRoot 'launcher.json'
$logDir = Join-Path $PSScriptRoot 'logs'
New-Item -ItemType Directory -Force $logDir | Out-Null
$errorFile = Join-Path $logDir 'launcher-error.txt'
# Qualquer erro vai para play\logs\launcher-error.txt e para uma caixa de mensagem.
trap {
    $text = "{0:s}`n{1}`n{2}" -f (Get-Date), ($_ | Out-String), $_.ScriptStackTrace
    $text | Out-File -Append -Encoding utf8 $errorFile
    Write-Host $text -ForegroundColor Red
    try { [Windows.Forms.MessageBox]::Show("O launcher falhou:`n`n$($_.Exception.Message)`n`nDetalhes em play\logs\launcher-error.txt", 'VIctory', 'OK', 'Error') | Out-Null } catch {}
    exit 1
}

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

# ---------- Configuração do jogo ----------
# Sempre Series S: o Series X dá ~5 GB a mais de memória ao jogo, e com 16 GB de RAM isso manda
# tudo para o arquivo de paginação. Saída 1080p, renderizada a 1280x720 pelo FidelityFX.
$console = 'series-s'

# Base: scripts\play.ps1 (commit cd8dfc0).
$base = [ordered]@{
    VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_RELAY = '2'; VICTORY_WIDE_BACK = '1'; VICTORY_CARD_REHASH_RUNS = '1'
    VICTORY_JOIN_COPIES = '1'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_RELAY_COPY = '1'; VICTORY_CARD_STEPS = '2'
    VICTORY_INDIRECT_BATCH = '2'; VICTORY_MAP_THREADS = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_CARD_AWAKE = '1'
    VICTORY_SHOW_AFTER = '1'; VICTORY_AMBIENT = '0.8'; VICTORY_D3D12_DRED = 'light'
}
# Os caminhos novos e mais rápidos (sem o envio adiantado de texturas, que guarda até 96 MB próprios).
$fast = [ordered]@{ VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'
    # Run 2026-11-30 00:12 (mundo aberto): a tradução das listas esperava até 500 ms por quadro por
    # pipelines (pipeline\make.rs) e até 245 ms pelo envio de texturas (draw.rs). Esperas curtas: o draw
    # sem pipeline pronto fica de fora um ou dois quadros e as texturas chegam um pouco mais devagar.
    VICTORY_PIPELINE_WAIT_MS = '50'; VICTORY_TEXTURE_STAGE_MS = '16' }
$safe = [ordered]@{ VICTORY_UNDER_WIDE = '0'; VICTORY_LAND_ECHO = '0' }
$patches = 'VICTORY_PORT_CONSTANTS', 'VICTORY_PORT_DESCRIPTORS', 'VICTORY_PORT_CBV', 'VICTORY_PORT_GUARD', 'VICTORY_PORT_JOURNAL'

# Limites de memória. Cada linha diz de qual rodada veio.
$lowMemory = [ordered]@{
    # Economia por pressão de RAM (residency.rs): segura o prefetch de texturas e solta memória
    # ociosa mais cedo. As categorias de memória vão para o log.
    VICTORY_RESIDENCY = '1'; VICTORY_RESIDENCY_LIMITED = '1'; VICTORY_MEMORY_CATEGORIES = '1'
    # Run 2026-11-26 21:00 (19 GB privados): cópias soltas da memória do jogo até 1 GB quando a RAM
    # aperta (eram 3,5 GB)...
    VICTORY_WINDOW_BUDGET_MB = '1024'
    # ...e até 1 GB de janelas só na VRAM, escritas pela CPU pelo Resizable BAR (heap GPU_UPLOAD),
    # sem cópia na memória compartilhada. Run 2026-11-27 10:37: VICTORY_CARD_WINDOWS_MB=1024 punha
    # ~1 GB na VRAM mas deixava a cópia da CPU na memória compartilhada (6.707 de 7.385 MB, nível 2
    # o tempo todo, 1,5 milhão de pedidos de janela recusados, objetos faltando).
    # tests\gpu_upload_probe.rs nesta 4070: 512 MB em GPU_UPLOAD = +512 MB de VRAM, +0 compartilhada.
    # (Com 1536 MB a VRAM encheu na run 08:10, por isso 1024.)
    VICTORY_WINDOWS_BAR_MB = '1024'
    # Janelas da memória do jogo no grid padrão de 4 MB. O de 1 MB (VICTORY_WINDOW_KB=1024 com
    # VICTORY_WINDOW_TAILS=1) foi pior: com ele, 3.540 MB de janelas cobriam só 2.215 MB de
    # memória do jogo (run 2026-11-27 09:55; o mesmo trecho em várias janelas, presas a
    # descritores, e VICTORY_WINDOW_MERGE juntou 0); com 4 MB, 2.856 MB cobriam 2.692 MB (08:10).
    # Run 2026-11-27 07:52 (21 GB privados): a CPU comparava ~230 MB por quadro de buffers de
    # 1-16 MB. A placa compara os de 1 MB para cima, até 512 MB (o padrão das placas de 8 GB).
    # 256 em vez de 512 (run 2026-11-30 05:36) deixou a placa ~4x mais lenta na cutscene (280 ms de trabalho
    # por quadro em vez de ~70): os buffers grandes voltaram para a RAM e a placa os lê pelo barramento. Fica 512.
    VICTORY_CARD_BUFFERS_MIN_MB = '1'; VICTORY_CARD_BUFFERS_MB = '512'
    # Listas de comandos paradas guardadas: 256 em vez de 512. Eram 96, mas com os alocadores
    # compartilhados (abaixo) uma lista parada custa só ~25-50 KB, e 96 eram poucas: a run
    # 2026-11-29 17:24 usava ~200 listas por quadro e criava ~70 novas por quadro (103.451 em 5 min).
    VICTORY_LIST_IDLE_MOST = '256'
    # O livro de memória do DRED (book.rs) guardava 400.000 registros do que já foi liberado, cada
    # um com nome e notas: provável causa dos +500.000 blocos pequenos em 4 min. Guarda 50.000.
    VICTORY_BOOK_GONE = '50000'
    # Alocadores de comandos compartilhados (host\alloc.rs): medido nesta 4070, cada alocador
    # próprio custa ~500 KB e uma lista num compartilhado 25 KB. ~1.200 listas: ~0,9 GB -> dezenas de MB.
    VICTORY_SHARED_ALLOCATORS = '1'
    # ...com 8 listas por alocador, não 32. Cada lista gravada prende ~207 KB de memória do driver
    # (contada como RAM usada pela placa) até o alocador inteiro ser resetado, e o driver nunca
    # devolve esse pool (tests\allocator_wc.rs, 2026-11-29): com 32, uma lista que demora prende 6,6 MB.
    # (4 foi tentado na run 2026-11-30 05:36 junto com cortes que pioraram tudo; volta a 8.)
    VICTORY_SHARED_ALLOCATOR_LISTS = '8'
    # Reserva de VRAM para render targets ainda não criados: 1.536 MB, não 3.072. O padrão foi medido
    # no Series X; no Series S eles ocupam ~1.400 MB (runs 2026-11-29). Com 3.072 sobrava uma reserva
    # fantasma de ~1,7 GB que travava a fila de texturas (15.672 esperando: tudo escuro, run 17:50).
    VICTORY_CARD_ROOM_FOR_TARGETS_MB = '1536'
    # O Windows dá à placa no máximo ~metade da RAM (7.385 MB aqui). Em todas as rodadas a placa
    # caiu quando esse uso chegou perto do limite (10:02: 7.127 de 7.385 MB no segundo da queda).
    # Acima de 80% a faxina solta janelas paradas mais cedo e segura o pré-carregamento de texturas;
    # acima de 90% também não cria buffers novos de envio de texturas (residency.rs, shadow.rs).
    VICTORY_GPU_SHARED_PRESSURE = '1'
}

# Gráficos leves: valores escritos no settings.xml do próprio jogo (storage\settings, em data_dir)
# antes de iniciar. Runs 10:37 e 10:54: a placa fica ~25% ocupada e o tempo vai em traduzir
# ~4.000 draws por quadro na CPU (VICTORY_THIN: ~1,7 s de trabalho de threads por quadro). Baixar
# sombras/resolução na GPU quase não muda o FPS; o que ajuda é o jogo pedir MENOS draws (LOD,
# grama, partículas com sombra, reflexo da água) e menos textura (memória, causa das quedas 0x887A0005).
# Os valores originais ficam em play\settings-original.json e voltam quando o nível volta a "Original".
# Cada grupo tem os níveis Médio e Baixo; "Original" não mexe em nada. Comentário = valor original.
$graphicsGroups = [ordered]@{
    Sombras = @{
        Label = 'Sombras / luz'
        Medio = [ordered]@{
            'advancedGraphics/shadowParticleShadows' = 'false'    # true
            'advancedGraphics/rtDynamicShadows' = 'false'         # true
        }
        Baixo = [ordered]@{
            'advancedGraphics/shadowParticleShadows' = 'false'    # true
            'advancedGraphics/rtDynamicShadows' = 'false'         # true
            'advancedGraphics/ssroSampleCount' = '1'              # 2: oclusão/reflexos de tela
            'advancedGraphics/lensFlaresScreenResDivExponent' = '3' # 2
        }
    }
    Lod = @{
        Label = 'LOD / distância'
        Medio = [ordered]@{
            'advancedGraphics/lodScale' = '0.800000'              # 1.0: distância de troca de LOD
            'advancedGraphics/grassLod' = '0.500000'              # 0.8: grama
        }
        # Run 14:27 (tudo Baixo, com decorationResolutionShift=2): parou no carregamento (int_prolo,
        # Prestream) e o jogo caiu. Fica no original; ver Texturas.
        Baixo = [ordered]@{
            'advancedGraphics/lodScale' = '0.600000'              # 1.0
            'advancedGraphics/grassLod' = '0.200000'              # 0.8
        }
    }
    Texturas = @{
        Label = 'Tamanho de textura'
        Medio = [ordered]@{
            'advancedGraphics/texLodScale_Global' = '1.500000'    # 1.0: >1 = mips menores (menos memória)
            'advancedGraphics/maxTexUpgradesPerFrame' = '3'       # 5
            'advancedGraphics/manualMipBias' = '-0.500000'        # -1.5
        }
        # maxTexUpgradesPerFrame=2 freava o streaming: o Prestream do prólogo não terminava a 3-4 fps
        # (run 14:27). Fica em 3, que funcionou no Médio (run 14:18).
        Baixo = [ordered]@{
            'advancedGraphics/texLodScale_Global' = '2.000000'    # 1.0: um nível abaixo
            'advancedGraphics/maxTexUpgradesPerFrame' = '3'       # 5
            'advancedGraphics/manualMipBias' = '0.000000'         # -1.5
        }
    }
    # Run 2026-11-29 22:04 (VICTORY_CARD_SPANS): a placa trabalha ~93 ms por quadro e é o limite agora. Os
    # viewports do jogo: a interface em 3840x2160, um alvo de 2560x1440 e a cena em 1280x720, para uma saída
    # de 1707x960 na tela. A interface em 1080p desenha 1/4 dos pixels. fsrQuality: quanto maior, mais o
    # FSR amplia de uma cena menor (a ver no log: "a viewport of the title", com Diagnóstico).
    Resolucao = @{
        Label = 'Resolução (UI, FSR)'
        Medio = [ordered]@{
            'video/uiResolution/width' = '1920'                # 3840: interface em 4K
            'video/uiResolution/height' = '1080'               # 2160
        }
        Baixo = [ordered]@{
            'video/uiResolution/width' = '1920'                # 3840
            'video/uiResolution/height' = '1080'               # 2160
            'graphics/fsrQuality' = '2'                        # 0: modo do FSR (teste: cena menor)
        }
    }
    Efeitos = @{
        Label = 'Efeitos (água, blur)'
        Medio = [ordered]@{
            'advancedGraphics/motionBlur' = 'false'               # true
            'advancedGraphics/sharpenEnabled' = 'false'           # true
        }
        Baixo = [ordered]@{
            'advancedGraphics/motionBlur' = 'false'               # true
            'advancedGraphics/sharpenEnabled' = 'false'           # true
            'advancedGraphics/waterReflectionSSR' = 'false'       # true
            'advancedGraphics/waterReflectionResX' = '256'        # 512
            'advancedGraphics/waterReflectionResY' = '128'        # 256
        }
    }
}
$levels = 'Original', 'Medio', 'Baixo'

# ---------- Configuração salva ----------
$cfg = [ordered]@{
    Exe = ''
    Gpu = ''; Patches = $true; Debug = $true; HeavyDebug = $false; Safe = $false; Unlock = $false; InPlace = $false
    Light = $false; Out720 = $false; Out936 = $false; Sparse = $true; SparseBar = $true; SparseCard = $true; NoRtPrep = $true; FrameGen = $true; FfxDir = 'C:\victory-data\fidelityfx'; DiagBuild = $false; ThinThreads = 12; TexVram = $false; Trace = $false; NoBackground = $false
    GfxSombras = ''; GfxLod = ''; GfxTexturas = ''; GfxEfeitos = ''; GfxResolucao = 'Medio'
    MemUpload = $false; MemVram = $false; MemTrim = $false; ViewCache = $true; LessLocks = $true; Profile = $false; Record = $false; JoinBarriers = $true; SlabVram = $true; ExactSlab = $true; PlacedOrder = $true; UnwatchedCompare = $true
}
if (Test-Path $settingsFile) {
    try { (Get-Content $settingsFile -Raw | ConvertFrom-Json).PSObject.Properties | ForEach-Object { if ($cfg.Contains($_.Name)) { $cfg[$_.Name] = $_.Value } } } catch {}
}
# Configs antigas só tinham "Gráficos leves" (tudo no Baixo).
foreach ($g in $graphicsGroups.Keys) {
    if ([string]$cfg["Gfx$g"] -notin $levels) { $cfg["Gfx$g"] = if ($cfg.Light) { 'Baixo' } else { 'Original' } }
}

# ---------- Janela ----------
$form = New-Object Windows.Forms.Form -Property @{
    Text = 'VIctory Launcher - CLONE CRÍTICO (VIctory-critical) - 16 GB / RTX 4070 Laptop'; Size = '600,830'; StartPosition = 'CenterScreen'
    FormBorderStyle = 'FixedDialog'; MaximizeBox = $false; Font = New-Object Drawing.Font('Segoe UI', 9.5)
}
$y = 15
function Add-Label($text, $yy, $xx = 15) {
    $l = New-Object Windows.Forms.Label -Property @{ Text = $text; Location = "$xx,$yy"; AutoSize = $true }
    $form.Controls.Add($l); $l
}

Add-Label 'Executável do jogo (game_scarlett_master.exe, na pasta completa do pacote):' $y | Out-Null; $y += 22
$exeBox = New-Object Windows.Forms.TextBox -Property @{ Location = "15,$y"; Width = 420 }
$exeBox.Text = [string]$cfg.Exe
$browse = New-Object Windows.Forms.Button -Property @{ Text = 'Procurar...'; Location = "445,$($y-1)"; Width = 85 }
$browse.Add_Click({
    $d = New-Object Windows.Forms.OpenFileDialog -Property @{ Filter = 'game_scarlett_master.exe|game_scarlett_master.exe|Executáveis|*.exe' }
    if ($d.ShowDialog() -eq 'OK') { $exeBox.Text = $d.FileName }
})
$form.Controls.AddRange(@($exeBox, $browse)); $y += 36

Add-Label 'GPU:' $y | Out-Null
$gpu = New-Object Windows.Forms.TextBox -Property @{ Location = "60,$($y-3)"; Width = 120; Text = $cfg.Gpu }
$form.Controls.Add($gpu)
Add-Label '(parte do nome; NVIDIA = RTX 4070)' $y 190 | Out-Null
$y += 30

$fixed = Add-Label ("Sempre: Series S, limites de memória para 16 GB, patches de renderer, " +
    "diagnóstico no log, e as otimizações do clone (menos locks, slab na VRAM, barreiras juntadas...). Sem ray tracing.") $y
$fixed.AutoSize = $false; $fixed.Size = '515,52'; $fixed.ForeColor = 'DimGray'
$y += 58

function Add-Check($text, $checked, $tip) {
    $c = New-Object Windows.Forms.CheckBox -Property @{ Text = $text; Location = "15,$script:y"; AutoSize = $true; Checked = [bool]$checked }
    (New-Object Windows.Forms.ToolTip).SetToolTip($c, $tip)
    $form.Controls.Add($c); $script:y += 26; $c
}
# Opções que ficam sempre ligadas (ou desligadas) e não aparecem: as que estavam marcadas na
# configuração em 2026-11-29 viraram parte do launcher. O resto do código as lê como as caixas de antes.
function Fixed([bool]$on) { [pscustomobject]@{ Checked = $on; Enabled = $true } }
$cPatches   = Fixed $true   # patches de renderer 1, 2, 5, 6 e 7 (VICTORY_PORT_*)
# Build de diagnóstico (target\diag) ou otimizado (target\release): caixa visível desde 2026-11-30 (ver $cDebug abaixo).
$cInPlace   = Fixed $false  # memória do jogo direto na placa: derrubou a placa (run 2026-11-27 08:50)
$cOut720    = Fixed $false  # saída 720p: o jogo caiu no prólogo com ela (run 2026-11-27 11:03)
$cTrace     = Fixed $true   # diagnóstico: timeline aos 120/160 s, tempo real da GPU, memoria.csv
$cRecord    = Fixed $false  # gravação de quadro para o replay: derrubou a placa duas vezes (22:29, 22:41)
$cMemUpload = Fixed $true   # upload limitado a 1 GB (VICTORY_UPLOAD_BUDGET_MB=1024)
$cMemVram   = Fixed $true   # VRAM baixa: texturas até 85% da placa, janelas na VRAM (VICTORY_VRAM_LOW=1)
$cMemTrim   = Fixed $false  # heap trim: no máximo dois cortes de memória juntos
$memChecks  = @($cMemUpload, $cMemVram, $cMemTrim)
# Otimizações da tradução e da placa (clone VIctory-critical, commits 861ee44..22e71c0), sempre ligadas
# fora do modo seguro: cache de views, menos locks, slab (na VRAM), fill na placa, memória não vigiada
# comparada, barreiras juntadas, barreiras do jogo só quando um comando precisa delas (VICTORY_UAV_BARRIER_SKIP).
$cViewCache = Fixed $true; $cLessLocks = Fixed $true; $cSlab = Fixed $true; $cPlaced = Fixed $true
$cUnwatched = Fixed $true; $cJoin = Fixed $true; $cSlabVram = Fixed $true

# O build de diagnóstico tem contadores e medidas em ~500 pontos do código da placa e é compilado com menos
# otimização (sem LTO, 16 unidades). O otimizado (target\release, LTO, sem o recurso diagnostics) é o normal para
# jogar: o FPS continua no título da janela e na linha de fps do log, mas sem HUD (F3) e sem os números detalhados.
$cDebug   = Add-Check 'Build de diagnóstico (HUD F3 e números no log; mais lento)' $cfg.DiagBuild 'Desmarcado: target\release\victory.exe (cargo build --locked --release -p victory). Marcado: target\diag\victory.exe, com o HUD (F3) e os números detalhados no log para achar problemas.'
$cHeavy   = Add-Check 'Depuração pesada: camada de debug do D3D12 + log debug (MUITO lento)' $cfg.HeavyDebug 'VICTORY_D3D12_DEBUG=1 e VICTORY_LOG=debug. Só para caçar um erro.'
$cSafe    = Add-Check 'Modo seguro (sem os caminhos novos e mais rápidos)' $cfg.Safe 'O primeiro teste quando algo dá errado: também desliga as otimizações fixas do clone.'
$cUnlock  = Add-Check 'Destravar acima de 30 fps (VICTORY_FRAME_INTERVAL_MS=16.667)' $cfg.Unlock 'Menus e vídeos chegam a 60; o relógio do jogo continua certo.'
$cSparse  = Add-Check 'Cópias esparsas da memória do jogo (menos RAM no mundo aberto)' $cfg.Sparse 'VICTORY_SPARSE_WINDOWS=1 (clone, 2026-11-30). As cópias da memória do jogo que a placa lê ocupavam 4 MB inteiros mesmo onde o jogo não tem nada: 57% eram buracos (censo da run 06:18). Com esta opção só os pedaços com dados ocupam RAM. Se aparecer defeito visual novo ou queda, desmarque.'
# Run 2026-11-30 09:17: só 20 cópias foram para a VRAM (eram 360 inteiras): o código não criava mais blocos na placa
# enquanto o PC estava "sob pressão de memória" (desde o 8º segundo). Corrigido no commit seguinte a 1e64319. Naquela
# run a placa foi removida (0x887A0005) aos ~20 min, sem causa no log.
# Run 2026-11-30 09:45 (com a correção): 443 cópias na VRAM, mas atualizar essas cópias custou 120-400 ms por quadro
# (era ~20 ms) e o jogo ficou a 1 fps. Fica desmarcada sempre que o launcher abre; marque só para testar.
$cSparseBar = Fixed $false   # VICTORY_SPARSE_BAR: experimental, lento (fora da versão pública)
# Run 2026-11-30 11:42 (release): só 631 MB de cópias couberam na VRAM (2,2 GB ficaram apontando para a RAM), a placa
# copiava 124 MB por quadro, FPS 10,6 (era 11) e a placa foi removida (0x887A0005) aos ~20 min, como na run com a VRAM
# escrita pelo barramento. Começa sempre desmarcada.
$cSparseCard = Fixed $false  # VICTORY_SPARSE_CARD: experimental, a placa caiu aos ~20 min (fora da versão pública)
$cNoRtPrep = Add-Check 'Sem a preparação do ray tracing (recomendado)' $cfg.NoRtPrep 'VICTORY_SKIP_PIPELINES com scripts\rt_work_off_hashes.txt: 43 shaders que só preparam o ray tracing, que este launcher deixa desligado. Lista de Dathinel (victory-4gb) via cool_fox, trazida de wardevsa/victory-pc-layer: lá a placa foi de ~95% a 66% ocupada com a mesma imagem.'
$cFrameGen = Add-Check 'Geração de quadros FSR 3.1 (DLLs da AMD em C:\victory-data\fidelityfx)' $cfg.FrameGen 'VICTORY_FSR_FRAMEGEN=1 e VICTORY_FSR_VERSION=3, portado do ReVIctory 925ac0a com os ajustes do Port Gellhorn para o Series S. A placa cria um quadro entre cada dois reais: ~2x os fps mostrados, com um pouco mais de atraso nos controles. Precisa de amd_fidelityfx_upscaler_dx12.dll e amd_fidelityfx_framegeneration_dx12.dll (FidelityFX SDK 2.4.0, Kits\FidelityFX\signedbin, do GitHub da AMD) na pasta. Sem elas o jogo roda normal.'
# Saída 1664x936: o jogo caiu no carregamento (run 2026-11-30 05:33). O FSR4 do Series S só aceita saída
# 1920x1080 ("maxUpscaleSize must be 1920x1080; received 1664x936") e o jogo divide por zero em +0x28f03e8,
# o mesmo lugar da queda com VICTORY_FFX_SCALE=0.5. Fica desligada.
$cOut936  = Fixed $false
$gfxBox = New-Object Windows.Forms.GroupBox -Property @{
    Text = 'Gráficos do jogo (settings.xml; "Original" devolve o valor de antes)'; Location = "15,$y"; Size = '515,170'
}
$form.Controls.Add($gfxBox)
$gfxCombos = [ordered]@{}
$gy = 22; $col = 0
foreach ($g in $graphicsGroups.Keys) {
    $x = 12 + 255 * $col
    $l = New-Object Windows.Forms.Label -Property @{ Text = $graphicsGroups[$g].Label + ':'; Location = "$x,$($gy + 3)"; AutoSize = $true }
    $cb = New-Object Windows.Forms.ComboBox -Property @{ Location = "$($x + 135),$gy"; Width = 100; DropDownStyle = 'DropDownList' }
    [void]$cb.Items.AddRange(@('Original', 'Médio', 'Baixo'))
    $cb.SelectedIndex = [Array]::IndexOf($levels, [string]$cfg["Gfx$g"])
    $tip = ($graphicsGroups[$g].Baixo.GetEnumerator() | ForEach-Object { "$($_.Key.Split('/')[-1]) = $($_.Value)" }) -join "`n"
    (New-Object Windows.Forms.ToolTip).SetToolTip($cb, "Baixo:`n$tip")
    $gfxBox.Controls.AddRange(@($l, $cb)); $gfxCombos[$g] = $cb
    if ($col -eq 1) { $gy += 32; $col = 0 } else { $col = 1 }
}
$gfxNote = New-Object Windows.Forms.Label -Property @{
    Location = "12,$($gy + 4)"; Size = '490,40'; ForeColor = 'DimGray'
    Text = 'Testados: Médio (run 14:18) e Baixo (run 15:47, 5-8 fps, ~4 mil draws contra ~12 mil no Original). Se travar no carregamento, volte para Médio.'
}
$gfxBox.Controls.Add($gfxNote)
$y += 178
$cTexVram = Add-Check 'Mais VRAM para texturas (janelas na VRAM 1536 -> 512 MB)' $cfg.TexVram 'Run 11:06: a VRAM ficou em 6.676 de 7.180 MB e as texturas novas pararam ("the card has no room"). Devolve ~1 GB às texturas, mas põe essas janelas de volta na memória compartilhada (risco de queda 0x887A0005).'
$cNoBg    = Add-Check 'Driver sem recompilar shaders em 2º plano (exige Modo de desenvolvedor do Windows)' $cfg.NoBackground 'VICTORY_D3D12_BACKGROUND=0. Sem o Modo de desenvolvedor (Configurações > Sistema > Para desenvolvedores) o driver recusa: o log diz ok=false e nada muda (run 16:02). Run 15:47: as 4 "D3D Background Thread" do driver ficaram a 100% (~213 ms de CPU cada por quadro) disputando CPU com a tradução.'
Add-Label 'Threads de tradução de listas (VICTORY_THIN_THREADS, 8 = padrão):' ($y + 2) | Out-Null
$nThreads = New-Object Windows.Forms.NumericUpDown -Property @{ Location = "440,$y"; Width = 60; Minimum = 4; Maximum = 24 }
$nThreads.Value = [Math]::Min(24, [Math]::Max(4, [int]$cfg.ThinThreads))
(New-Object Windows.Forms.ToolTip).SetToolTip($nThreads, '12 rendeu mais que 16 (runs 2026-11-29 18:17 e 18:24).')
$form.Controls.Add($nThreads); $y += 30
$cProfile = Add-Check 'Perfil de CPU dos 125 aos 155 s (VICTORY_PROFILE; raramente derruba o jogo)' $cfg.Profile 'crates\victory-loader\src\profile.rs: grava as pilhas das threads mais ocupadas (scripts\profile-report.ps1 lê). Run 2026-11-29 22:04 caiu aos 2:19 dentro dele (RtlLookupFunctionEntry leu um ponteiro nulo). Só ligue quando precisar do perfil.'
$y += 6

$status = New-Object Windows.Forms.Label -Property @{ Location = "15,$y"; Size = '515,48'; ForeColor = 'DimGray' }
$form.Controls.Add($status); $y += 54

$play  = New-Object Windows.Forms.Button -Property @{ Text = 'Jogar'; Location = "15,$y"; Size = '160,36'; Font = New-Object Drawing.Font('Segoe UI', 10, [Drawing.FontStyle]::Bold) }
$warm  = New-Object Windows.Forms.Button -Property @{ Text = 'Aquecer pipelines'; Location = "185,$y"; Size = '160,36' }
$logs  = New-Object Windows.Forms.Button -Property @{ Text = 'Abrir logs'; Location = "355,$y"; Size = '175,36' }
$form.Controls.AddRange(@($play, $warm, $logs))
$form.AcceptButton = $play

# ---------- Lógica ----------
function Save-Config {
    $cfg.Exe = $exeBox.Text; $cfg.Gpu = $gpu.Text
    $cfg.Patches = $cPatches.Checked; $cfg.Debug = $cDebug.Checked; $cfg.DiagBuild = $cDebug.Checked; $cfg.HeavyDebug = $cHeavy.Checked
    $cfg.Safe = $cSafe.Checked; $cfg.Unlock = $cUnlock.Checked; $cfg.InPlace = $cInPlace.Checked
    foreach ($g in $gfxCombos.Keys) { $cfg["Gfx$g"] = $levels[[Math]::Max(0, $gfxCombos[$g].SelectedIndex)] }
    $cfg.Light = $false; $cfg.Out720 = $cOut720.Checked; $cfg.Out936 = $cOut936.Checked; $cfg.Sparse = $cSparse.Checked; $cfg.SparseBar = $cSparseBar.Checked; $cfg.SparseCard = $cSparseCard.Checked; $cfg.NoRtPrep = $cNoRtPrep.Checked; $cfg.FrameGen = $cFrameGen.Checked
    $cfg.NoBackground = $cNoBg.Checked
    $cfg.TexVram = $cTexVram.Checked; $cfg.ThinThreads = [int]$nThreads.Value; $cfg.Trace = $cTrace.Checked
    $cfg.MemUpload = $cMemUpload.Checked; $cfg.MemVram = $cMemVram.Checked; $cfg.MemTrim = $cMemTrim.Checked
    $cfg.ViewCache = $cViewCache.Checked
    $cfg.LessLocks = $cLessLocks.Checked
    $cfg.Profile = $cProfile.Checked
    $cfg.Record = $cRecord.Checked
    $cfg.JoinBarriers = $cJoin.Checked
    $cfg.SlabVram = $cSlabVram.Checked
    $cfg.ExactSlab = $cSlab.Checked
    $cfg.PlacedOrder = $cPlaced.Checked
    $cfg.UnwatchedCompare = $cUnwatched.Checked
    $cfg | ConvertTo-Json | Out-File -Encoding utf8 $settingsFile
}

function Get-GameSettingsFile {
    # data_dir do victory.toml (ou o padrão), storage\settings\settings.xml de qualquer título.
    $dataDir = Join-Path $env:LOCALAPPDATA 'victory\data'
    $toml = Join-Path $repo 'victory.toml'
    if (Test-Path $toml) {
        $m = Select-String -Path $toml -Pattern "^\s*data_dir\s*=\s*'([^']+)'" | Select-Object -First 1
        if ($m) { $dataDir = $m.Matches[0].Groups[1].Value }
    }
    if (-not (Test-Path $dataDir)) { return $null }
    Get-ChildItem $dataDir -Directory | ForEach-Object { Join-Path $_.FullName 'storage\settings\settings.xml' } |
        Where-Object { Test-Path $_ } | Select-Object -First 1
}

# Junta o que os níveis escolhidos pedem (chave do settings.xml -> valor).
function Get-WantedGraphics {
    $want = [ordered]@{}
    foreach ($g in $gfxCombos.Keys) {
        $level = $levels[[Math]::Max(0, $gfxCombos[$g].SelectedIndex)]
        if ($level -eq 'Original') { continue }
        $graphicsGroups[$g][$level].GetEnumerator() | ForEach-Object { $want[$_.Key] = $_.Value }
    }
    $want
}

# Aplica os níveis no settings.xml do jogo e devolve ao original o que não é mais pedido.
# Devolve linhas para o config.txt.
function Set-GameGraphics($want) {
    $file = Get-GameSettingsFile
    $origFile = Join-Path $PSScriptRoot 'settings-original.json'
    if (-not $file) {
        if ($want.Count) { return @('settings.xml: não achado (o jogo cria na primeira vez; rode uma vez e escolha de novo)') }
        return @()
    }
    $orig = [ordered]@{}
    if (Test-Path $origFile) { (Get-Content $origFile -Raw | ConvertFrom-Json).PSObject.Properties | ForEach-Object { $orig[$_.Name] = $_.Value } }
    if (-not $want.Count -and -not $orig.Count) { return @() }   # tudo Original e nada a restaurar: não toca no arquivo
    $xml = New-Object Xml.XmlDocument; $xml.PreserveWhitespace = $true; $xml.Load($file)
    $root = $xml.DocumentElement
    $lines = @()
    foreach ($k in $want.Keys) {
        $node = $root.SelectSingleNode($k)
        if (-not $node) { $lines += "settings.xml: $k não existe"; continue }
        if (-not $orig.Contains($k)) { $orig[$k] = $node.GetAttribute('value') }
        $node.SetAttribute('value', $want[$k])
        $lines += "settings.xml: $k=$($want[$k]) (original $($orig[$k]))"
    }
    foreach ($k in @($orig.Keys)) {
        if ($want.Contains($k)) { continue }
        $node = $root.SelectSingleNode($k)
        if ($node) { $node.SetAttribute('value', [string]$orig[$k]); $lines += "settings.xml: $k=$($orig[$k]) (restaurado)" }
        $orig.Remove($k)
    }
    if ($orig.Count) { $orig | ConvertTo-Json | Out-File -Encoding utf8 $origFile }
    elseif (Test-Path $origFile) { Remove-Item $origFile }
    Copy-Item $file "$file.bak" -Force
    $w = New-Object Xml.XmlTextWriter($file, (New-Object Text.UTF8Encoding($false)))
    try { $xml.Save($w) } finally { $w.Close() }
    $lines
}

function Get-Victory {
    $b = if ($cDebug.Checked -or $cHeavy.Checked) { 'diag' } else { 'release' }
    Join-Path $repo "target\$b\victory.exe"
}

function Test-Ready {
    $exe = $exeBox.Text.Trim()
    if (-not $exe) { return "Escolha o executável da sua cópia do jogo (game_scarlett_master.exe) em Procurar..." }
    if (-not (Test-Path $exe)) { return "Não achei o executável do jogo:`n$exe" }
    $dir = Split-Path $exe -Parent
    # O jogo procura as próprias DLLs ao lado do executável (early_xmas tinha só o .exe).
    $missing = 'XboxBvhBuilder.dll', 'amd_fidelityfx_loader_xbox.dll', 'libHttpClient.GDK.dll', 'Bink2Scarlett.dll' |
        Where-Object { -not (Test-Path (Join-Path $dir $_)) }
    if ($missing) { return "Faltam arquivos do jogo ao lado do executável:`n$($missing -join ', ')`n`nEscolha o .exe na pasta completa do pacote." }
    $v = Get-Victory
    if (-not (Test-Path $v)) {
        $build = if ($v -match '\\diag\\') { 'cargo build --locked --profile diag -p victory --features diagnostics' } else { 'cargo build --locked --release -p victory' }
        return "Sem $v.`nCompile: $build"
    }
    $null
}

function Initialize-Toml {
    # victory.toml (ignorado pelo Git): criado se não existir, com o jogo e cache fora do repositório.
    $toml = Join-Path $repo 'victory.toml'
    if (Test-Path $toml) { return }
    $dir = Split-Path $exeBox.Text -Parent
    @"
[paths]
game_dir = '$dir'
cache_dir = 'C:\victory-data\cache'
data_dir = 'C:\victory-data\data'
"@ | Out-File -Encoding utf8 $toml
}

function Set-VictoryEnv {
    $keep = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR'
    if ($env:VICTORY_FSR_FRAMEGEN -eq '1') {
        $keep += 'VICTORY_FSR_FRAMEGEN', 'VICTORY_FSR_VERSION', 'VICTORY_FG_FENCE_WAIT', 'VICTORY_FRAMEGEN_HUDLESS', 'VICTORY_FRAMEGEN_DEBUG'
    }
    Get-ChildItem Env:VICTORY_* | Where-Object { $_.Name -notin $keep } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
    $e = [ordered]@{}
    foreach ($set in $base, $(if ($cSafe.Checked) { $safe } else { $fast }), $lowMemory) {
        $set.GetEnumerator() | ForEach-Object { $e[$_.Key] = $_.Value }
    }
    if ($gpu.Text.Trim()) { $e.VICTORY_D3D12_ADAPTER = $gpu.Text.Trim() }
    if ($cPatches.Checked) { $patches | ForEach-Object { $e[$_] = '1' } }
    if ($cUnlock.Checked) { $e.VICTORY_FRAME_INTERVAL_MS = '16.667' }
    if ($cOut720.Checked -and $cOut720.Enabled) { $e.VICTORY_OUTPUT = '1280x720' }
    # Saída 1664x936 (crates\victory-loader\src\resolution.rs): a cena fica ~1109x624 em vez de 1280x720.
    if ($cOut936.Checked) { $e.VICTORY_OUTPUT = '1664x936' }
    if ($cTexVram.Checked) { $e.VICTORY_WINDOWS_BAR_MB = '512' }
    if ($cNoBg.Checked) { $e.VICTORY_D3D12_BACKGROUND = '0' }
    if (-not $cSafe.Checked) { $e.VICTORY_THIN_THREADS = [string][int]$nThreads.Value }
    # Estágio 1 em memória privada e, com o page pool feito committed (xmem.rs, do Codex), também
    # nas janelas que caem nas views dele. O pool inteiro conta no commit de uma vez (arquivo de
    # paginação), não na RAM.
    if ($cInPlace.Checked -and $cInPlace.Enabled) { $e.VICTORY_INPLACE = '1'; $e.VICTORY_POOL_COMMITTED = '1' }
    if ($cDebug.Checked -or $cHeavy.Checked) { $e.VICTORY_PANEL = '1' }
    if ($cHeavy.Checked) { $e.VICTORY_D3D12_DEBUG = '1'; $e.VICTORY_LOG = 'debug' }
    # (512 foi tentado na run 2026-11-30 05:36 junto com cortes que pioraram tudo; volta a 1024.)
    if ($cMemUpload.Checked) { $e.VICTORY_UPLOAD_BUDGET_MB = '1024' }
    # Texturas até 85% da placa. Com 75% (run 2026-11-29 17:50), somado à reserva de render targets,
    # a fila de texturas parava com a placa em ~72%: 15.672 texturas esperando, vistas como pretas.
    if ($cMemVram.Checked) {
        $e.VICTORY_VRAM_LOW = '1'; $e.VICTORY_VRAM_LOW_PERCENT = '85'
        if (-not $cTexVram.Checked) { $e.VICTORY_WINDOWS_BAR_MB = '1536' }
    }
    if ($cMemTrim.Checked) { $e.VICTORY_HEAP_TRIM = '15' }
    # Otimizações fixas do clone, fora do modo seguro (que deve rodar como o upstream).
    if (-not $cSafe.Checked) {
        $e.VICTORY_VIEW_CACHE = '1'; $e.VICTORY_LESS_LOCKS = '1'; $e.VICTORY_EXACT_SLAB = '1'; $e.VICTORY_SLAB_VRAM = '1'
        $e.VICTORY_PLACED_ORDER = '1'; $e.VICTORY_UNWATCHED_COMPARE = '1'; $e.VICTORY_JOIN_BARRIERS = '1'; $e.VICTORY_UAV_BARRIER_SKIP = '1'
        # De wardevsa/victory-pc-layer (2026-11-30): sem a preparação do ray tracing (o construtor de estruturas fica
        # desligado aqui) e cada textura com hash no máximo uma vez por quadro.
        $rtList = Join-Path $repo 'scripts\rt_work_off_hashes.txt'
        if ($cNoRtPrep.Checked -and (Test-Path $rtList)) { $e.VICTORY_SKIP_PIPELINES = (Get-Content -LiteralPath $rtList -Raw).Trim() }
        $e.VICTORY_TEXTURE_ONCE_A_FRAME = '1'
        # Geração de quadros FSR 3.1 (2026-12-04): só com as duas DLLs da AMD na pasta.
        $ffx = [string]$cfg.FfxDir
        if ($cFrameGen.Checked -and $ffx -and (Test-Path (Join-Path $ffx 'amd_fidelityfx_framegeneration_dx12.dll')) -and (Test-Path (Join-Path $ffx 'amd_fidelityfx_upscaler_dx12.dll'))) {
            $e.VICTORY_FIDELITYFX_DIR = $ffx; $e.VICTORY_FSR_FRAMEGEN = '1'; $e.VICTORY_FSR_VERSION = '3'
        }
        # Cópias esparsas (crates\victory-gpu\src\sparse_windows.rs): RAM só onde o jogo tem páginas.
        if ($cSparse.Checked) { $e.VICTORY_SPARSE_WINDOWS = '1' }
        # ...também as que ficam na VRAM (VICTORY_SPARSE_BAR, 2026-11-30): cabem ~2x mais cópias nos 1.536 MB.
        if ($cSparse.Checked -and $cSparseBar.Checked) { $e.VICTORY_SPARSE_BAR = '1' }
        # Cópias com um lado na VRAM, copiado pela própria placa (VICTORY_SPARSE_CARD, 2026-11-30): a CPU escreve
        # na RAM como hoje e a placa copia só o que mudou para a VRAM antes de cada envio. A VRAM das janelas
        # (1.536 MB) vai para elas em vez das janelas inteiras escritas pela CPU pelo barramento (BAR).
        if ($cSparse.Checked -and $cSparseCard.Checked -and -not $cSparseBar.Checked) {
            $e.VICTORY_SPARSE_CARD = '1'; $e.VICTORY_CARD_WINDOWS_MB = '1536'; $e.VICTORY_WINDOWS_BAR_MB = '0'
        }
    }
    $e.GetEnumerator() | ForEach-Object { Set-Item "Env:$($_.Key)" $_.Value }
    $e
}

function Show-Memory {
    $os = Get-CimInstance Win32_OperatingSystem
    $commit = $os.FreeVirtualMemory / 1MB; $ram = $os.FreePhysicalMemory / 1MB
    $msg = "RAM livre {0:N1} GB · commit livre {1:N1} GB" -f $ram, $commit
    $warn = $false
    if ($commit -lt 24) { $msg += "`nPouca memória virtual: aumente o arquivo de paginação para 32-48 GB (o jogo passa de 20 GB)."; $warn = $true }
    elseif ($ram -lt 8) { $msg += "`nFeche navegador, Discord e o que puder: cada GB livre de RAM vira FPS."; $warn = $true }
    $status.Text = $msg
    $status.ForeColor = if ($warn) { 'DarkOrange' } else { 'DimGray' }
}

function Start-Victory([string[]]$arguments, [string]$tag) {
    Save-Config
    $problem = Test-Ready
    if (@($memChecks | Where-Object Checked).Count -gt 2) { $problem = 'Os três cortes de memória novos não podem ir juntos: desmarque um.' }
    if ($problem) { [Windows.Forms.MessageBox]::Show($problem, 'VIctory', 'OK', 'Warning') | Out-Null; return }
    Initialize-Toml
    $e = Set-VictoryEnv
    $graphics = @(Set-GameGraphics (Get-WantedGraphics))
    $stamp = '{0:yyyy-MM-dd-HHmmss}-{1}' -f (Get-Date), $tag
    $out = Join-Path $logDir "$stamp.log"; $err = Join-Path $logDir "$stamp.err.log"
    $v = Get-Victory
    # Runs 11:06 e 11:23: o gameplay vai de ~65 s a ~200 s depois de iniciar.
    if ($cTrace.Checked -and $tag -eq 'jogo' -and -not $cRecord.Checked) {
        # A timeline (VICTORY_TIMELINE) saiu das rodadas normais em 2026-11-30: medição pesada custa FPS.
        # Perfil de CPU (crates\victory-loader\src\profile.rs): as pilhas das threads mais ocupadas a cada
        # 4 ms, dos 125 aos 155 s (entre as duas timelines). Leia com scripts\profile-report.ps1.
        if ($cProfile.Checked) {
            $e.VICTORY_PROFILE = "125,155,4,$(Join-Path $logDir "$stamp-perfil.txt")"
            Set-Item Env:VICTORY_PROFILE $e.VICTORY_PROFILE
        }
        # Tempo real da placa por submissão, pelos timestamps dela (host\spans.rs): o "on the GPU" da
        # linha de fps é uma espera da CPU, e os 92% de fila ocupada (run 21:36) não dizem quanto é trabalho.
        $e.VICTORY_CARD_SPANS = '1'; Set-Item Env:VICTORY_CARD_SPANS '1'
        # Censo leve das janelas na memória compartilhada (inplace.rs, aos 30 e 150 s, numa thread própria):
        # quanto das cópias a placa poderia ler direto da memória do jogo (fase 1 do plano de 2026-11-30).
        $e.VICTORY_INPLACE_CENSUS = '1'; Set-Item Env:VICTORY_INPLACE_CENSUS '1'
    }
    $header = @("victory: $v", "args: $($arguments -join ' ')") + ($e.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) + $graphics
    $header | Out-File -Encoding utf8 (Join-Path $logDir "$stamp.config.txt")
    $status.Text = 'Iniciando...'; $form.Refresh()
    try {
        $proc = Start-Process -FilePath $v -ArgumentList $arguments -WorkingDirectory $repo `
            -RedirectStandardOutput $out -RedirectStandardError $err -PassThru
        if ($cTrace.Checked -and $tag -eq 'jogo') {
            Start-Process powershell.exe -WindowStyle Hidden -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass',
                '-File', "`"$(Join-Path $PSScriptRoot 'Sample-Memory.ps1')`"", '-ProcessId', $proc.Id,
                '-Out', "`"$(Join-Path $logDir "$stamp-memoria.csv")`"") | Out-Null
        }
        $status.ForeColor = 'DarkGreen'
        $status.Text = "Iniciado ($tag). Log: play\logs\$stamp.err.log`nA primeira vez engasga enquanto os pipelines são montados." + $(if ($cDebug.Checked) { ' F3 mostra/esconde o HUD.' } else { '' })
    } catch {
        [Windows.Forms.MessageBox]::Show("Falhou ao iniciar: $_", 'VIctory', 'OK', 'Error') | Out-Null
    }
}

$play.Add_Click({ Start-Victory @('run', "`"$($exeBox.Text)`"", '--execute', '--console', $console) 'jogo' })
$warm.Add_Click({ Start-Victory @('warm', '--used') 'warm' })
$logs.Add_Click({ Start-Process explorer.exe $logDir })
$form.Add_Shown({ $form.TopMost = $true; $form.Activate(); $form.TopMost = $false; Show-Memory })
$form.Add_FormClosing({ Save-Config })
# A janela cresceu com as caixas do clone: em telas baixas ela rola em vez de passar da borda.
$wa = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
if ($form.Height -gt $wa.Height) { $form.AutoScroll = $true; $form.Height = $wa.Height; $form.Width += 20 }
[void]$form.ShowDialog()
