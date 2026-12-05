# Times `alc usage --offline` before and after the native parse cache (WP4).
#
#   powershell -File scripts/bench/usage-wp4.ps1 -Before <old alc.exe> -After <new alc.exe> `
#       -Scratch <dir> -UsageHome <throwaway home>
#
# Every run uses a throwaway --config-dir under -Scratch, so no cache is ever
# written into the real config directory. The Claude and Codex histories are
# read from -UsageHome (USERPROFILE, HOME, CLAUDE_CONFIG_DIR=<home>\.claude,
# CODEX_HOME=<home>\.codex are pointed at it for the runs), never from the real
# profile: the script refuses a home that is the real profile or its .claude /
# .codex. Make a synthetic one with new-usage-home.ps1. Every ALC_*_BIN and
# ALC_PAIRMUX is a stub (BenchSafety.ps1), although `usage --offline` starts none.
# For a realistic ledger and price map, copy usage.jsonl and litellm-prices.json
# into -Scratch\cfg first (never the real config directory itself).
#
# before_cold is -Before's first run against an empty config dir; before_repeat
# its further runs (it has no parse cache, so each one is cold too). after_cold
# is -After's first run against a fresh copy of that config dir (no parse cache
# yet); after_warm its further runs, with the cache.
#
# Each run reports two times: `wall`, as the parent sees it, which includes
# creating the process; and `lifetime`, the kernel's process start to exit.
# On a machine where process creation is slow or erratic, compare lifetimes,
# and read wall times next to the spawn baseline (`alc --version`).
param(
    [Parameter(Mandatory)] [string]$Before,
    [Parameter(Mandatory)] [string]$After,
    [Parameter(Mandatory)] [string]$Scratch,
    [Parameter(Mandatory)] [string]$UsageHome,
    [int]$Warm = 3,
    [int]$BeforeRepeat = 2
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')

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
    [ordered]@{
        wall_s     = [math]::Round($sw.Elapsed.TotalSeconds, 2)
        lifetime_s = [math]::Round(($process.ExitTime - $process.StartTime).TotalSeconds, 2)
        cpu_s      = [math]::Round($process.TotalProcessorTime.TotalSeconds, 2)
    }
}

New-Item -ItemType Directory -Force $Scratch | Out-Null
$UsageHome = (Resolve-Path -LiteralPath $UsageHome).Path
$sandbox = New-BenchSandbox -Dir $Scratch -HomeDir $UsageHome
$saved = Set-BenchEnvironment $sandbox
try {
    $unsafe = @(Get-BenchSafetyProblems)
    if ($unsafe.Count) { throw ("refusing to run: " + ($unsafe -join '; ')) }
    $base = Join-Path $Scratch 'cfg'
    New-Item -ItemType Directory -Force $base | Out-Null
    $fresh = Join-Path $Scratch 'cfg-after'
    if (Test-Path $fresh) { Remove-Item -Recurse -Force $fresh }
    Copy-Item -Recurse $base $fresh
    $usage = 'usage --offline --no-tui'

    $spawn = @(foreach ($i in 1..5) { Measure-Run $After '--version' })
    [ordered]@{
        usage_home        = $UsageHome
        spawn_alc_version = $spawn
        before_cold       = Measure-Run $Before "--config-dir `"$base`" $usage"
        before_repeat     = @(foreach ($i in 1..$BeforeRepeat) { Measure-Run $Before "--config-dir `"$base`" $usage" })
        after_cold        = Measure-Run $After "--config-dir `"$fresh`" $usage"
        after_warm        = @(foreach ($i in 1..$Warm) { Measure-Run $After "--config-dir `"$fresh`" $usage" })
    } | ConvertTo-Json -Depth 4
}
finally {
    Restore-BenchEnvironment $saved
}
