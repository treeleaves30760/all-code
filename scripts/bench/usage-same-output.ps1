# Checks that two alc builds print the same `usage --offline` report, byte for
# byte, in every output format, on the same history.
#
#   powershell -File scripts/bench/usage-same-output.ps1 -Before <alc.exe> -After <alc.exe> `
#       -Scratch <dir> -UsageHome <throwaway home>
#
# -UsageHome is a synthetic home made by new-usage-home.ps1 (never the real
# profile: the sandbox refuses one). Each build gets its own throwaway
# --config-dir under -Scratch. -After runs every case twice - once building its
# parse cache, once from it - and both runs must match -Before; -Before runs
# once per case. JSON is compared with `generated_at` blanked, the one field
# that names the moment of the run. The PNG cases compare the files written.
# Exits 0 when every case matches, 1 otherwise, and prints one line per case.
#
# -Kept (WP8, kept statistics) runs -After in every state a kept result can
# be in, each compared with -Before:
#   cold        nothing cached (the first run, which also keeps a result)
#   kept fresh  nothing changed since: the kept result as it stands
#   no cache    --no-cache: no cache of either kind used
#   parse only  the kept results deleted, the parse cache warm
#   kept after changes  2 transcripts and 1 rollout grown and 1 transcript
#               added since the kept result (UsageChanges.ps1); -Before is run
#               on the same changed home. The home is put back after each case.
param(
    [Parameter(Mandatory)] [string]$Before,
    [Parameter(Mandatory)] [string]$After,
    [Parameter(Mandatory)] [string]$Scratch,
    [Parameter(Mandatory)] [string]$UsageHome,
    [switch]$Kept
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')
. (Join-Path $PSScriptRoot 'UsageChanges.ps1')

$cases = [ordered]@{
    'plain'             = 'usage --offline --no-tui'
    'details'           = 'usage --offline --no-tui --details'
    'daily'             = 'usage --offline --no-tui --daily'
    'monthly'           = 'usage --offline --no-tui --monthly'
    'weekly window'     = 'usage weekly --offline --no-tui'
    'yearly window'     = 'usage yearly --offline --no-tui --details'
    'json'              = 'usage --offline --json'
    'json daily'        = 'usage --offline --json --daily'
    'json monthly'      = 'usage --offline --json --monthly'
    'json local zone'   = 'usage --offline --json --daily --timezone local'
    'json named zone'   = 'usage --offline --json --monthly --timezone Asia/Kathmandu'
    'json since/until'  = 'usage --offline --json --since 2025-01-01 --until 2025-07-01'
    'json claude only'  = 'usage --offline --json --source claude'
    'json codex only'   = 'usage --offline --json --source codex --daily'
    'chart png'         = 'usage --offline --no-tui --chart=<png>'
    'wrapped png'       = 'usage --offline --json --wrapped=<png>'
}

function Invoke-Case([string]$Exe, [string]$Config, [string]$Arguments, [string]$Png) {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Exe
    $info.Arguments = "--config-dir `"$Config`" " + $Arguments.Replace('<png>', "`"$Png`"")
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.StandardOutputEncoding = [Text.Encoding]::UTF8
    $process = [Diagnostics.Process]::Start($info)
    $out = $process.StandardOutput.ReadToEndAsync()
    $err = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    $text = $out.Result
    if ($Arguments.Contains('--json')) {
        $text = [regex]::Replace($text, '"generated_at": \d+', '"generated_at": 0')
        # The ledger's path names each build's own config dir.
        $text = $text.Replace($Config.Replace('\', '\\'), '<config>')
    }
    # The PNG's own path is the one difference the two runs are told to make.
    $stderr = $err.Result
    if ($Png) { $stderr = $stderr.Replace($Png, '<png>') }
    $bytes = ''
    if ($Png -and (Test-Path $Png)) {
        $bytes = (Get-FileHash -Algorithm SHA256 $Png).Hash
        Remove-Item $Png
    }
    return "exit $($process.ExitCode)`n--- stdout`n$text`n--- stderr`n$stderr`n--- png $bytes"
}

New-Item -ItemType Directory -Force $Scratch | Out-Null
$UsageHome = (Resolve-Path -LiteralPath $UsageHome).Path
$sandbox = New-BenchSandbox -Dir $Scratch -HomeDir $UsageHome
$saved = Set-BenchEnvironment $sandbox
$failed = 0
try {
    $unsafe = @(Get-BenchSafetyProblems)
    if ($unsafe.Count) { throw ("refusing to run: " + ($unsafe -join '; ')) }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $beforeCfg = Join-Path $Scratch "same-before-$stamp"
    $afterCfg = Join-Path $Scratch "same-after-$stamp"
    New-Item -ItemType Directory -Force $beforeCfg, $afterCfg | Out-Null
    foreach ($name in $cases.Keys) {
        $arguments = $cases[$name]
        $png = if ($arguments.Contains('<png>')) { Join-Path $Scratch "same-$stamp.png" } else { '' }
        $expected = Invoke-Case $Before $beforeCfg $arguments $png
        $runs = [ordered]@{}
        $runs['cold'] = Invoke-Case $After $afterCfg $arguments $png
        $runs['warm'] = Invoke-Case $After $afterCfg $arguments $png
        $changedExpected = $null
        if ($Kept) {
            $runs['kept fresh'] = Invoke-Case $After $afterCfg $arguments $png
            $runs['no cache'] = Invoke-Case $After $afterCfg ($arguments + ' --no-cache') $png
            Get-ChildItem -LiteralPath (Join-Path $afterCfg 'cache') -Filter 'usage-stats-*' -ErrorAction SilentlyContinue | Remove-Item -Force
            $runs['parse only'] = Invoke-Case $After $afterCfg $arguments $png
            # parse only kept a result again; now the history moves on.
            try {
                Add-UsageChanges (Get-UsageChangeTargets $UsageHome) $UsageHome
                $changedExpected = Invoke-Case $Before $beforeCfg $arguments $png
                $runs['kept after changes'] = Invoke-Case $After $afterCfg $arguments $png
            }
            finally { Undo-UsageChanges }
        }
        $differ = @(foreach ($state in $runs.Keys) {
                $want = if ($state -eq 'kept after changes') { $changedExpected } else { $expected }
                if (-not ($runs[$state] -ceq $want)) { $state }
            })
        $same = $differ.Count -eq 0
        if (-not $same) {
            $failed++
            $file = Join-Path $Scratch ("same-$stamp-" + ($name -replace '[^a-z0-9]+', '-'))
            [IO.File]::WriteAllText("$file-before.txt", $expected)
            if ($changedExpected) { [IO.File]::WriteAllText("$file-before-changed.txt", $changedExpected) }
            foreach ($state in $runs.Keys) {
                [IO.File]::WriteAllText("$file-after-$($state -replace ' ', '-').txt", $runs[$state])
            }
        }
        $verdict = if ($same) { 'same' } else { 'DIFFERENT: ' + ($differ -join ', ') }
        $note = if ($changedExpected -and $changedExpected -ceq $expected) { '  (the changes did not show in this case)' } else { '' }
        '{0,-18} {1}  ({2} bytes, {3} states){4}' -f $name, $verdict, $expected.Length, $runs.Count, $note
    }
}
finally {
    Undo-UsageChanges
    Restore-BenchEnvironment $saved
}
if ($failed) { "$failed case(s) differ; the outputs are under $Scratch"; exit 1 }
'every case is the same'
exit 0
