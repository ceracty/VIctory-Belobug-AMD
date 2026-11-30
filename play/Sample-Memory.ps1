# Amostra a memória do PC e do victory.exe a cada 2 s enquanto o processo vive (Diagnóstico do launcher).
# Usa as classes WMI de desempenho, que não mudam de nome no Windows em português.
# PagesInputPersec = páginas lidas do disco (arquivo de paginação) por segundo: se for alto no gameplay,
# a falta de RAM é o que segura o FPS.
param([int]$ProcessId, [string]$Out)
'hora,ram_livre_mb,paginas_lidas_do_disco_s,leituras_do_disco_s,page_faults_victory_s,working_set_privado_mb,privado_total_mb,cpu_victory_pct' |
    Out-File -Encoding utf8 $Out
while (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue) {
    try {
        $m = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory
        $p = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$ProcessId"
        '{0:HH:mm:ss},{1},{2},{3},{4},{5},{6},{7}' -f (Get-Date), $m.AvailableMBytes, $m.PagesInputPersec, $m.PageReadsPersec,
            $p.PageFaultsPersec, [long]($p.WorkingSetPrivate / 1MB), [long]($p.PrivateBytes / 1MB), $p.PercentProcessorTime |
            Out-File -Append -Encoding utf8 $Out
    } catch {}
    Start-Sleep -Seconds 2
}
