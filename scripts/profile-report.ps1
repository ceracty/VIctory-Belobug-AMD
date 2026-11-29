# Reads a profile written with VICTORY_PROFILE=<from>,<to>,<ms>,<file> (crates\victory-loader\src\profile.rs)
# and says where the sampled threads' time went: the functions of victory.exe named from its .pdb
# (the build the profile was made with), other modules by name.
#   scripts\profile-report.ps1 -Profile launcher\logs\<run>-perfil.txt [-Build diag] [-Top 30]
# Threads are grouped by name: the list translators (victory-list-*), our other threads (victory-*),
# and the title's. For each group: samples, the modules the samples were in, then the functions by
# their own samples (the top frame) and by samples under them (anywhere in the stack, once a stack).
param(
    [Parameter(Mandatory)][string]$Profile,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [int]$Top = 30
)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot "..\target\$Build\victory.exe"
if (-not (Test-Path $exe)) { throw "No $exe" }
$exe = (Resolve-Path $exe).Path

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class VictorySymbols {
    [DllImport("dbghelp.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SymInitializeW(IntPtr process, string searchPath, bool invade);
    [DllImport("dbghelp.dll", SetLastError = true)]
    static extern uint SymSetOptions(uint options);
    [DllImport("dbghelp.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern ulong SymLoadModuleExW(IntPtr process, IntPtr file, string image, string module, ulong baseOfDll, uint size, IntPtr data, uint flags);
    [DllImport("dbghelp.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SymFromAddrW(IntPtr process, ulong address, out ulong displacement, IntPtr symbol);
    static readonly IntPtr Process = new IntPtr(0x7163);
    static bool started;
    // undecorated, line numbers off, fail critical errors (deferred loads named nothing)
    public static bool Load(string image, string pdbDir, ulong at) {
        if (!started) {
            SymSetOptions(0x2 | 0x10 | 0x200);
            if (!SymInitializeW(Process, pdbDir, false)) return false;
            started = true;
        }
        return SymLoadModuleExW(Process, IntPtr.Zero, image, null, at, 0, IntPtr.Zero, 0) != 0;
    }
    public static string Name(ulong at, ulong rva) {
        if (!started) return null;
        ulong Base = at;
        const int MaxName = 2000;
        IntPtr buffer = Marshal.AllocHGlobal(88 + MaxName * 2);
        try {
            for (int i = 0; i < 88; i++) Marshal.WriteByte(buffer, i, 0);
            Marshal.WriteInt32(buffer, 0, 88);          // SizeOfStruct (SYMBOL_INFOW)
            Marshal.WriteInt32(buffer, 80, MaxName);    // MaxNameLen
            ulong displacement;
            if (!SymFromAddrW(Process, Base + rva, out displacement, buffer)) return null;
            int len = Marshal.ReadInt32(buffer, 76);    // NameLen
            return Marshal.PtrToStringUni(new IntPtr(buffer.ToInt64() + 84), Math.Min(len, MaxName));
        } finally { Marshal.FreeHGlobal(buffer); }
    }
}
'@
# Where each module is loaded for naming (any distinct bases): victory.exe from its .pdb, the
# system's from their exports (enough to tell a lock wait, RtlAcquireSRWLock*, from a sleep).
$modules = [ordered]@{ 'victory.exe' = @($exe, 0x140000000) }
$at = 0x200000000
foreach ($m in 'ntdll.dll', 'KERNELBASE.dll', 'kernel32.dll', 'win32u.dll') {
    $modules[$m] = @((Join-Path $env:SystemRoot "System32\$m"), $at); $at += 0x100000000
}
$loaded = @{}
foreach ($m in $modules.Keys) {
    $loaded[$m] = [VictorySymbols]::Load($modules[$m][0], (Split-Path $exe -Parent), [uint64]$modules[$m][1])
}
if (-not $loaded['victory.exe']) { Write-Warning "No symbols for ${exe}: functions are shown as addresses." }

$threads = @{}
$stacks = New-Object System.Collections.Generic.List[object]
foreach ($line in [System.IO.File]::ReadLines((Resolve-Path $Profile).Path)) {
    if ($line -match '^thread (\d+) (\S+) (\d+) (\d+) ?(.*)$') {
        $threads[$matches[1]] = [pscustomobject]@{ Cpu = [int]$matches[3]; Samples = [int]$matches[4]; Name = $matches[5] }
    } elseif ($line -match '^stack (\d+) (\d+) (\d+) (.*)$') {
        $stacks.Add([pscustomobject]@{ Thread = $matches[1]; Count = [int]$matches[3]; Frames = $matches[4].TrimEnd(';').Split(';') })
    }
}
$names = @{}
function Get-FrameName([string]$frame) {
    if ($names.ContainsKey($frame)) { return $names[$frame] }
    $name = $frame
    if ($frame -match '^(.+?)\+0x([0-9a-f]+)$') {
        $module = $matches[1]; $rva = [Convert]::ToUInt64($matches[2], 16)
        $key = @($modules.Keys) | Where-Object { $_ -eq $module } | Select-Object -First 1
        $resolved = if ($key -and $loaded[$key]) { [VictorySymbols]::Name([uint64]$modules[$key][1], $rva) }
        $name = if ($resolved) { if ($key -eq 'victory.exe') { $resolved } else { "${module}!$resolved" } } else { $module }
    } else {
        $name = 'the title or no module'
    }
    $names[$frame] = $name
    $name
}
function Get-Group([string]$thread) {
    $t = $threads[$thread]
    $n = if ($t) { $t.Name } else { '' }
    if ($n -like 'victory-list-*') { 'list translators (victory-list-*)' }
    elseif ($n -like 'victory*') { 'our other threads' }
    else { "the title's threads and others" }
}

$groups = $stacks | Group-Object { Get-Group $_.Thread }
foreach ($g in $groups | Sort-Object { ($_.Group | Measure-Object Count -Sum).Sum } -Descending) {
    $total = ($g.Group | Measure-Object Count -Sum).Sum
    ''
    "===== $($g.Name): $total samples"
    $self = @{}; $under = @{}; $byModule = @{}
    foreach ($s in $g.Group) {
        $innermost = Get-FrameName $s.Frames[0]
        $self[$innermost] = $self[$innermost] + $s.Count
        $module = if ($s.Frames[0] -match '^(.+?)\+0x') { $matches[1] } else { 'the title or no module' }
        $byModule[$module] = $byModule[$module] + $s.Count
        $seen = @{}
        foreach ($f in $s.Frames) {
            $n = Get-FrameName $f
            if (-not $seen.ContainsKey($n)) { $seen[$n] = $true; $under[$n] = $under[$n] + $s.Count }
        }
    }
    '-- modules the samples were in:'
    $byModule.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 8 | ForEach-Object { '{0,6:N1} %  {1}' -f (100.0 * $_.Value / $total), $_.Key }
    "-- functions by their own samples:"
    $self.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $Top | ForEach-Object { '{0,6:N1} %  {1}' -f (100.0 * $_.Value / $total), $_.Key }
    "-- functions by samples under them:"
    $under.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $Top | ForEach-Object { '{0,6:N1} %  {1}' -f (100.0 * $_.Value / $total), $_.Key }
}
