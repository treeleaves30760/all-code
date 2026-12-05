# Times `alc usage --offline --no-tui` in the four states a person meets, for
# up to three builds (WP8, kept statistics):
#
#   cold        no cache of any kind: a fresh --config-dir every run
#   parse-only  the per-file parse cache warm, no kept statistics (they are
#               deleted before every run)
#   unchanged   case A: nothing changed since the last run
#   changed     case B: before every run 3 of the history files get new rows
#               (2 Claude transcripts, 1 Codex rollout) and 1 new transcript
#               appears, as agents at work would leave them
#
#   powershell -File scripts/bench/usage-kept.ps1 -Builds "base=<alc.exe>,before=<alc.exe>,after=<alc.exe>" `
#       -Scratch <dir> -UsageHome <throwaway home> [-Runs 10] [-Out result.json]
#
# -Builds takes both forms: one comma-separated string (what `powershell -File`
# passes) or a PowerShell array (`& .\usage-kept.ps1 -Builds base=<exe>,after=<exe>`).
#
# Safety, as usage-wp4.ps1: every run has a throwaway --config-dir under
# -Scratch; the histories are read from -UsageHome (a synthetic home made by
# new-usage-home.ps1; the sandbox refuses the real profile); every agent CLI
# and pairmux is a stub. The `changed` state writes into -UsageHome: it appends
# to three files and adds new ones, and when the script ends (also on error)
# it truncates the three files back to their original length and time and
# deletes the files it added, so the home is left as it was found.
#
# A build that has no kept statistics (base, before) simply rebuilds in every
# state; its numbers are what a person waited before. Each run reports wall
# time as the parent sees it, process creation included; the spawn baseline
# (`cmd /c exit` and `alc --version`) is measured at the start and the end.
param(
    [Parameter(Mandatory)] [string[]]$Builds,
    [Parameter(Mandatory)] [string]$Scratch,
    [Parameter(Mandatory)] [string]$UsageHome,
    [int]$Runs = 10,
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')
$Builds = @(ConvertTo-BenchBuildList $Builds)

function Measure-Run([string]$Exe, [string]$Arguments) {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Exe
    $info.Arguments = $Arguments
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $process = [Diagnostics.Process]::Start($info)
    $null = $process.StandardOutput.ReadToEndAsync()
    $null = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    $sw.Stop()
    if ($process.ExitCode -ne 0) { throw "$Exe $Arguments exited $($process.ExitCode)" }
    return [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
}

function Summarize([double[]]$Times) {
    $sorted = @($Times | Sort-Object)
    [ordered]@{
        runs      = $sorted.Count
        median_ms = $sorted[[int][math]::Floor(($sorted.Count - 1) / 2)]
        min_ms    = $sorted[0]
        max_ms    = $sorted[-1]
        all_ms    = $Times
    }
}

function Measure-Spawn([string]$Exe) {
    $cmd = @(foreach ($i in 1..15) { Measure-Run "$env:SystemRoot\System32\cmd.exe" '/c exit' })
    $version = @(foreach ($i in 1..15) { Measure-Run $Exe '--version' })
    [ordered]@{ cmd_exit = (Summarize $cmd); alc_version = (Summarize $version) }
}

. (Join-Path $PSScriptRoot 'UsageChanges.ps1')

# --- The runs ------------------------------------------------------------------

New-Item -ItemType Directory -Force $Scratch | Out-Null
$UsageHome = (Resolve-Path -LiteralPath $UsageHome).Path
$sandbox = New-BenchSandbox -Dir $Scratch -HomeDir $UsageHome
$saved = Set-BenchEnvironment $sandbox
$usage = 'usage --offline --no-tui'
$result = [ordered]@{ usage_home = $UsageHome; runs = $Runs; machine = $env:COMPUTERNAME; started = (Get-Date).ToString('o') }
try {
    $unsafe = @(Get-BenchSafetyProblems)
    if ($unsafe.Count) { throw ("refusing to run: " + ($unsafe -join '; ')) }
    $targets = Get-UsageChangeTargets $UsageHome
    $result.changed_files = $targets
    $first = ($Builds[0] -split '=', 2)[1]
    $result.spawn_start = Measure-Spawn $first
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    foreach ($spec in $Builds) {
        $name, $exe = $spec -split '=', 2
        if (-not (Test-Path -LiteralPath $exe)) { throw "no build at $exe" }
        $states = [ordered]@{}
        # cold: a fresh, empty configuration directory every run.
        $cold = @(foreach ($i in 1..$Runs) {
                $cfg = Join-Path $Scratch "kept-$stamp-$name-cold-$i"
                New-Item -ItemType Directory -Force $cfg | Out-Null
                Measure-Run $exe "--config-dir `"$cfg`" $usage"
                Remove-Item -Recurse -Force $cfg
            })
        $states.cold = Summarize $cold
        # One configuration directory for the rest, warmed once.
        $cfg = Join-Path $Scratch "kept-$stamp-$name"
        New-Item -ItemType Directory -Force $cfg | Out-Null
        $null = Measure-Run $exe "--config-dir `"$cfg`" $usage"
        $kept = Join-Path $cfg 'cache'
        $parse = @(foreach ($i in 1..$Runs) {
                Get-ChildItem -LiteralPath $kept -Filter 'usage-stats-*' -ErrorAction SilentlyContinue | Remove-Item -Force
                Measure-Run $exe "--config-dir `"$cfg`" $usage"
            })
        $states.parse_only = Summarize $parse
        $null = Measure-Run $exe "--config-dir `"$cfg`" $usage"
        $unchanged = @(foreach ($i in 1..$Runs) { Measure-Run $exe "--config-dir `"$cfg`" $usage" })
        $states.unchanged = Summarize $unchanged
        try {
            $changed = @(foreach ($i in 1..$Runs) {
                    Add-UsageChanges $targets $UsageHome
                    Measure-Run $exe "--config-dir `"$cfg`" $usage"
                })
        }
        finally { Undo-UsageChanges }
        $states.changed = Summarize $changed
        $states.exe = $exe
        $result[$name] = $states
        "{0,-8} cold {1,8} | parse-only {2,8} | unchanged {3,8} | changed {4,8}  (median ms)" -f $name, $states.cold.median_ms, $states.parse_only.median_ms, $states.unchanged.median_ms, $states.changed.median_ms
    }
    $result.spawn_end = Measure-Spawn $first
}
finally {
    Undo-UsageChanges
    Restore-BenchEnvironment $saved
}
$json = $result | ConvertTo-Json -Depth 6
if ($Out) { $json | Out-File -Encoding utf8 $Out }
$json
