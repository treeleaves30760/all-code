<#
.SYNOPSIS
  Reproducible wall-clock benchmark of alc command-line latency (Windows).

.DESCRIPTION
  Runs each alc command N times after a warm-up and reports min / median / p90 / max
  in milliseconds, as a table on the console and as JSON at -OutJson.

  The same run also measures the machine's process-spawn baseline
  (`cmd /c exit` and a trivial native exe) so results taken on different days or
  machines can be normalised (column "xSpawn" = median / median of the native baseline).

  Every process is started with stdin/stdout/stderr on NUL (no TTY), so
  interactive dashboards never open and nothing waits for input.

  Each run starts suspended inside its own Job object (JobRunner.cs, compiled with
  Add-Type; no admin needed), which adds whole-tree accounting per command:
    procs     processes the command created, itself included (every child counts:
              the front->generation re-exec, codex/pairmux probes, mise shims, ...)
    cpuMedian user+kernel CPU of the whole tree (15.6 ms granularity)
    readMB    bytes read by the whole tree (shows the per-run SHA-256 of alc.exe)
    stubCalls calls the run made to the stub agents / pairmux (see below)
  Iterations run round-robin across cases so drift in spawn latency hits all alike.

  No real agent CLI is ever started (BenchSafety.ps1, StubAgent.cs). Every alc
  case runs with:
    - every ALC_*_BIN override (claude, codex, opencode, pi, copilot, goose, qwen,
      kimi, agy) and ALC_PAIRMUX pointing at a stub under -Scratch\stubs, which
      answers `--version`, `codex login status` and `pairmux version` in a few ms
      and refuses everything else;
    - a throwaway home (USERPROFILE, HOME, CLAUDE_CONFIG_DIR, CODEX_HOME): an empty
      one under -Scratch, or -UsageHome (a synthetic transcript set made by
      new-usage-home.ps1); never the real profile;
    - ALC_LITELLM_URL=off and no ANTHROPIC_* / OPENAI_* variables, so `usage` makes
      no network call (the throwaway home holds no account credentials).
  Before anything runs the environment is checked (Get-BenchSafetyProblems). If an
  override is unset, relative, missing, a mise shim, or the very program PATH
  resolves to, or a home is the real profile, every alc case is REFUSED: recorded
  with exit "refused" and not run, instead of falling through to the real tool.
  So `doctor --plain` here measures alc's own cost, not codex's or pairmux's: the
  stubs answer in milliseconds, where a real `codex` behind a mise shim is five
  processes and hundreds of milliseconds a call. -PairmuxExe <exe> answers
  `pairmux version` with a real pairmux instead (pairmux is not an agent).

  usage / usage --offline read every transcript under the throwaway home; with a
  large synthetic -UsageHome they take seconds to tens of seconds a run.

  Safety: nothing reads or writes the real configuration or cache. APPDATA and
  LOCALAPPDATA point into -Scratch too (New-BenchSandbox), so without -ConfigDir
  alc's default config dir is an empty throwaway <Scratch>\appdata\Roaming\alc,
  and the parse cache and kept statistics `usage` and `tps` write go to
  <Scratch>\appdata\Local\alc\cache - never the real %APPDATA%\alc or
  %LOCALAPPDATA%\alc (Get-BenchSafetyProblems refuses the run if either is real).
  Without -ConfigDir only the read-only cases run. With -ConfigDir (which must be
  a throwaway directory: it must not be the real %APPDATA%\alc), every command
  gets `--config-dir <dir>` and the write/launch cases are added too (config
  init/upsert, dry-run launches). The environment is restored however the run
  ends. The harness never runs hub stop / kill / update / bridge stop; a run that
  exceeds -TimeoutSec is stopped through its own Job object, which also takes
  the run's whole tree with it if this host dies (JobRunner.cs).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench\bench-cli.ps1 `
     -Alc C:\Users\User\.local\bin\alc.exe -OutJson scripts\bench\baseline\installed-3.2.0.json

.EXAMPLE
  # An installed-layout copy, a throwaway config dir and a synthetic usage home:
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench\bench-cli.ps1 `
     -Alc C:\scratch\inst-new\alc.exe -ConfigDir C:\scratch\cfg-new -Scratch C:\scratch\sandbox `
     -UsageHome C:\scratch\usage-home -OutJson C:\scratch\cli-new.json
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)] [string] $Alc,
    [string] $ConfigDir,
    [int] $Iterations = 15,
    [int] $Warmup = 1,
    [string] $OutJson,
    [string] $Label,
    # Commands (by name) to skip, e.g. -Skip doctor,usage
    [string[]] $Skip = @(),
    # Only run these commands (by name); default all.
    [string[]] $Only = @(),
    # Per-run timeout; a run that exceeds it is killed (its whole tree) and recorded as a timeout.
    [int] $TimeoutSec = 120,
    # Iterations for slow commands (doctor, usage), which can take tens of seconds each.
    [int] $SlowIterations = 5,
    # Where the stubs, the empty throwaway home and the stub-call log go.
    [string] $Scratch = (Join-Path $env:TEMP 'alc-bench-cli'),
    # A throwaway home holding .claude and .codex transcripts for `usage`; default an empty one.
    [string] $UsageHome,
    # A real pairmux to answer `pairmux version` instead of the stub (optional).
    [string] $PairmuxExe
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$Alc = (Resolve-Path -LiteralPath $Alc).Path
if (-not $Label) { $Label = $Alc }

if ($ConfigDir) {
    $real = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::ApplicationData)) 'alc'
    $full = [System.IO.Path]::GetFullPath($ConfigDir).TrimEnd('\')
    if ($full -ieq [System.IO.Path]::GetFullPath($real).TrimEnd('\')) {
        throw "-ConfigDir must be a throwaway directory, not the real config dir $real"
    }
    New-Item -ItemType Directory -Force -Path $full | Out-Null
    $ConfigDir = $full
}

# --- sandbox: a stub for every agent and pairmux, a throwaway home ------------
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')
$Scratch = [System.IO.Path]::GetFullPath($Scratch)
if ($UsageHome) { $UsageHome = (Resolve-Path -LiteralPath $UsageHome).Path }
$sandbox = New-BenchSandbox -Dir $Scratch -HomeDir $UsageHome
if ($PairmuxExe) { $sandbox['ALC_PAIRMUX'] = (Resolve-Path -LiteralPath $PairmuxExe).Path }
$stubLog = $sandbox['ALC_BENCH_STUB_LOG']
$savedSandbox = Set-BenchEnvironment $sandbox
# Restored however the run ends (the matching `finally` is after the runs).
try {
$skipCheck = @()
if ($PairmuxExe) { $skipCheck = @('ALC_PAIRMUX') }
$unsafe = @(Get-BenchSafetyProblems -Skip $skipCheck)
if ($unsafe.Count) {
    Write-Warning ("REFUSING every alc case: this environment could start a real tool or read a real home:`n  " + ($unsafe -join "`n  "))
}
Write-Host "sandbox: stubs in $(Join-Path $Scratch 'stubs'); home $($sandbox['USERPROFILE']); pairmux $($sandbox['ALC_PAIRMUX'])"
Write-Host "note: doctor here measures alc's own cost; its codex and pairmux probes are answered by stubs in a few ms."

function Get-StubCallCount {
    if (-not (Test-Path -LiteralPath $stubLog)) { return 0 }
    return @([System.IO.File]::ReadAllLines($stubLog)).Count
}

# --- one timed process run -------------------------------------------------
# Each run is started suspended inside its own Job object (JobRunner.cs), so we
# also get whole-tree accounting: processes created, CPU, bytes read.
if (-not ('AlcBenchJob' -as [type])) {
    Add-Type -TypeDefinition (Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'JobRunner.cs'))
}
function Invoke-Timed {
    param([string] $File, [string[]] $Arguments, [hashtable] $Env = @{})
    $line = (@($File) + $Arguments | ForEach-Object {
            if ($_ -match '[\s"]' -or $_ -eq '') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
        }) -join ' '
    $saved = @{}
    foreach ($k in $Env.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $Env[$k]) }
    $callsBefore = Get-StubCallCount
    try { $r = [AlcBenchJob]::Run($line, (Get-Location).Path, $TimeoutSec * 1000) }
    finally { foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) } }
    $stubCalls = (Get-StubCallCount) - $callsBefore
    [pscustomobject]@{
        Ms        = [math]::Round($r.Ms, 1)
        Exit      = $r.Exit
        TimedOut  = $r.TimedOut
        Processes = $r.Processes
        CpuMs     = [math]::Round($r.UserMs + $r.KernelMs, 1)
        ReadMB    = [math]::Round($r.ReadMB, 1)
        StubCalls = $stubCalls
    }
}

function Get-Stats([double[]] $xs) {
    $s = @($xs | Sort-Object)
    $n = $s.Count
    $pick = { param($q) $s[[math]::Min($n - 1, [math]::Max(0, [math]::Ceiling($q * $n) - 1))] }
    $median = if ($n % 2) { $s[($n - 1) / 2] } else { ($s[$n / 2 - 1] + $s[$n / 2]) / 2 }
    [ordered]@{
        n      = $n
        min    = [math]::Round($s[0], 1)
        median = [math]::Round($median, 1)
        p90    = [math]::Round((& $pick 0.9), 1)
        max    = [math]::Round($s[$n - 1], 1)
    }
}

# --- case list ----------------------------------------------------------------
$cfg = @()
if ($ConfigDir) { $cfg = @('--config-dir', $ConfigDir) }
$cmdExe = Join-Path $env:SystemRoot 'System32\cmd.exe'
$native = Join-Path $env:SystemRoot 'System32\hostname.exe'

$cases = New-Object System.Collections.ArrayList
function Add-Case($name, $file, $arguments, $group, [switch] $Slow, [hashtable] $Env = @{}) {
    [void]$cases.Add([pscustomobject]@{ Name = $name; File = $file; Args = $arguments; Group = $group; Slow = [bool]$Slow; Env = $Env })
}

Add-Case 'baseline: cmd /c exit' $cmdExe @('/c', 'exit') 'baseline'
Add-Case 'baseline: hostname.exe' $native @() 'baseline'
# Only a pairmux given with -PairmuxExe: the one PATH finds is the owner's own.
if ($PairmuxExe) { Add-Case 'baseline: pairmux --version' $sandbox['ALC_PAIRMUX'] @('--version') 'baseline' }

# Read-only against whichever config is in use.
Add-Case '--version'         $Alc @('--version') 'alc'
Add-Case '--help'            $Alc @('--help') 'alc'
Add-Case 'usage --help'      $Alc (@('usage', '--help')) 'alc'
Add-Case 'config path'       $Alc ($cfg + @('config', 'path')) 'alc'
Add-Case 'config show'       $Alc ($cfg + @('config', 'show')) 'alc'
Add-Case 'sessions'          $Alc ($cfg + @('sessions')) 'alc'
Add-Case 'sessions --json'   $Alc ($cfg + @('sessions', '--json')) 'alc'
Add-Case 'hub status'        $Alc ($cfg + @('hub', 'status')) 'alc'
Add-Case 'remote status'     $Alc ($cfg + @('remote', 'status')) 'alc'
Add-Case 'bridge status'     $Alc ($cfg + @('bridge', 'status')) 'alc'
Add-Case 'models'            $Alc ($cfg + @('models')) 'alc'
Add-Case 'tps'               $Alc ($cfg + @('tps', '--no-tui')) 'alc'
Add-Case 'usage --offline'   $Alc ($cfg + @('usage', '--no-tui', '--offline')) 'alc' -Slow
Add-Case 'usage'             $Alc ($cfg + @('usage', '--no-tui')) 'alc' -Slow
Add-Case 'doctor --plain'    $Alc ($cfg + @('doctor', '--plain')) 'alc' -Slow

if ($ConfigDir) {
    # Mutating / launch-path cases: only inside the throwaway config dir.
    Add-Case 'config upsert (write)' $Alc ($cfg + @('config', 'upsert', 'bench-ollama', '--kind', 'ollama', '--model', 'bench')) 'throwaway'
    Add-Case 'dry-run claude'        $Alc ($cfg + @('--dry-run', 'claude')) 'throwaway'
    Add-Case 'dry-run codex'         $Alc ($cfg + @('--dry-run', 'codex')) 'throwaway'
    Add-Case 'dry-run --codex claude' $Alc ($cfg + @('--dry-run', '--codex', 'claude')) 'throwaway'
}

$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$Skip = @($Skip | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ($Only.Count) { $cases = @($cases | Where-Object { $_.Group -eq 'baseline' -or $Only -contains $_.Name }) }
if ($Skip.Count) { $cases = @($cases | Where-Object { $Skip -notcontains $_.Name }) }
# Every alc case may start an agent or pairmux (doctor, models, dry-run, ...) or read
# a home (usage, tps): none of them runs unless the sandbox checked out.
$refused = @()
if ($unsafe.Count) {
    $refused = @($cases | Where-Object { $_.Group -ne 'baseline' })
    $cases = @($cases | Where-Object { $_.Group -eq 'baseline' })
}

# --- run ----------------------------------------------------------------------
$version = if ($unsafe.Count) { '(not asked: refused)' } else { (& $Alc --version 2>$null) -join ' ' }
Write-Host "alc: $Alc ($version)  iterations=$Iterations warmup=$Warmup config=$(if ($ConfigDir) { $ConfigDir } else { "sandbox default $(Join-Path $sandbox['APPDATA'] 'alc') (read-only cases only)" })"

$results = @()
# Warm-up every case, then run the iterations round-robin across cases, so slow
# drift in the machine's spawn latency (large and noisy on some machines) hits
# every case alike instead of whichever case happened to run last.
foreach ($c in $cases) { for ($i = 0; $i -lt $Warmup; $i++) { [void](Invoke-Timed $c.File $c.Args $c.Env) } }
$allRuns = @{}
foreach ($c in $cases) { $allRuns[$c.Name] = New-Object System.Collections.ArrayList }
for ($i = 0; $i -lt $Iterations; $i++) {
    foreach ($c in $cases) {
        $n = if ($c.Slow) { [math]::Min($Iterations, $SlowIterations) } else { $Iterations }
        if ($i -ge $n) { continue }
        [void]$allRuns[$c.Name].Add((Invoke-Timed $c.File $c.Args $c.Env))
    }
    Write-Host -NoNewline "$($i + 1) "
}
Write-Host ''
foreach ($c in $cases) {
    $runs = @($allRuns[$c.Name])
    $st = Get-Stats ($runs | ForEach-Object { $_.Ms })
    $exits = ($runs | ForEach-Object { $_.Exit } | Sort-Object -Unique) -join ','
    $results += [pscustomobject]([ordered]@{
            name     = $c.Name
            group    = $c.Group
            command  = (@([System.IO.Path]::GetFileName($c.File)) + $c.Args) -join ' '
            n        = $st.n
            min      = $st.min
            median   = $st.median
            p90      = $st.p90
            max      = $st.max
            exit     = $exits
            timeouts = @($runs | Where-Object { $_.TimedOut }).Count
            procs    = (($runs | ForEach-Object { $_.Processes } | Sort-Object -Unique) -join ',')
            cpuMedian = (Get-Stats ($runs | ForEach-Object { $_.CpuMs })).median
            readMB   = (Get-Stats ($runs | ForEach-Object { $_.ReadMB })).median
            stubCalls = (($runs | ForEach-Object { $_.StubCalls } | Sort-Object -Unique) -join ',')
            samples  = @($runs | ForEach-Object { $_.Ms })
        })
}
foreach ($c in $refused) {
    $results += [pscustomobject]([ordered]@{
            name = $c.Name; group = $c.Group
            command = (@([System.IO.Path]::GetFileName($c.File)) + $c.Args) -join ' '
            n = 0; min = $null; median = $null; p90 = $null; max = $null
            exit = 'refused'; timeouts = 0; procs = ''; cpuMedian = $null; readMB = $null; stubCalls = ''
            samples = @()
        })
}
}
finally {
    Restore-BenchEnvironment $savedSandbox
}

$nativeMedian = ($results | Where-Object { $_.name -eq 'baseline: hostname.exe' }).median
foreach ($r in $results) {
    $x = $null
    if ($null -ne $r.median) { $x = [math]::Round($r.median / [math]::Max(1, $nativeMedian), 1) }
    $r | Add-Member -NotePropertyName xSpawn -NotePropertyValue $x
}

$results | Format-Table name, n, min, median, p90, max, xSpawn, procs, cpuMedian, readMB, stubCalls, exit, timeouts -AutoSize | Out-String -Width 200 | Write-Host

if ($OutJson) {
    $dir = Split-Path -Parent ([System.IO.Path]::GetFullPath($OutJson))
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $doc = [ordered]@{
        label        = $Label
        alc          = $Alc
        version      = $version
        configDir    = if ($ConfigDir) { $ConfigDir } else { $null }
        sandbox      = [ordered]@{
            stubs   = Join-Path $Scratch 'stubs'
            home    = $sandbox['USERPROFILE']
            pairmux = $sandbox['ALC_PAIRMUX']
            refused = @($unsafe)
            note    = "every ALC_*_BIN (and ALC_PAIRMUX unless -PairmuxExe) is a stub answering in milliseconds: doctor measures alc's own cost, not the tools'"
        }
        iterations   = $Iterations
        slowIterations = $SlowIterations
        warmup       = $Warmup
        timestampUtc = (Get-Date).ToUniversalTime().ToString('o')
        machine      = [ordered]@{
            computer = $env:COMPUTERNAME
            os       = [System.Environment]::OSVersion.VersionString
            cpus     = [System.Environment]::ProcessorCount
            defenderRealtime = try { -not (Get-MpPreference).DisableRealtimeMonitoring } catch { $null }
        }
        results      = $results
    }
    $doc | ConvertTo-Json -Depth 6 | Out-File -Encoding utf8 -FilePath $OutJson
    Write-Host "wrote $OutJson"
}
