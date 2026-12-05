# Times the hub's GET /api/usage/history?days=30 when the hub has no answer
# in memory - the request a person waits on when they open the usage tab -
# for up to three builds, in three states (WP8, kept statistics):
#
#   parse-only  the parse cache warm, no kept statistics (deleted before each sample)
#   unchanged   case A: the kept result of the last sample, nothing changed since
#   changed     case B: 2 transcripts and 1 rollout grown, 1 transcript added since
#
#   powershell -File scripts/bench/usage-hub-history.ps1 -Builds "base=<alc.exe>,after=<alc.exe>" `
#       -Scratch <dir> -UsageHome <throwaway home> [-Runs 10] [-Out result.json]
#
# -Builds takes both forms: one comma-separated string (what `powershell -File`
# passes) or a PowerShell array (`& .\usage-hub-history.ps1 -Builds base=<exe>,after=<exe>`).
#
# The hub keeps answers in memory for minutes, so every sample is a hub of its
# own: started with `alc hub start` on a throwaway --config-dir whose
# remote.toml says `port = 0`, asked once, stopped with `alc hub stop`, and its
# PID checked gone before the next. The histories are read from -UsageHome (a
# synthetic home, new-usage-home.ps1); every agent CLI and pairmux is a stub
# (BenchSafety.ps1). Changes made to -UsageHome are undone at the end, also on
# error (UsageChanges.ps1). Anything this script started that is still alive at
# the end is stopped and reported.
param(
    [Parameter(Mandatory)] [string[]]$Builds,
    [Parameter(Mandatory)] [string]$Scratch,
    [Parameter(Mandatory)] [string]$UsageHome,
    [int]$Runs = 10,
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Net.Http
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')
. (Join-Path $PSScriptRoot 'UsageChanges.ps1')
$Builds = @(ConvertTo-BenchBuildList $Builds)

# Records (BenchSafety.ps1) of every hub this run started: stopped, if it
# comes to that, only through Stop-BenchProcess.
$script:Started = New-Object System.Collections.ArrayList

function Invoke-Alc([string]$Exe, [string]$Config, [string]$Arguments) {
    $info = New-Object Diagnostics.ProcessStartInfo $Exe
    $info.Arguments = "--config-dir `"$Config`" $Arguments"
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    $out = $process.StandardOutput.ReadToEndAsync()
    $err = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(120000)) { try { $process.Kill() } catch { }; throw "alc $Arguments did not finish" }
    return [pscustomobject]@{ Code = $process.ExitCode; Out = $out.Result; Err = $err.Result }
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

function Measure-SpawnBaseline {
    $times = @(foreach ($i in 1..15) {
            $sw = [Diagnostics.Stopwatch]::StartNew()
            $info = New-Object Diagnostics.ProcessStartInfo "$env:SystemRoot\System32\cmd.exe", '/c exit'
            $info.UseShellExecute = $false
            $info.CreateNoWindow = $true
            [Diagnostics.Process]::Start($info).WaitForExit()
            [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
        })
    Summarize $times
}

# One sample: a hub of its own, one request, the hub stopped and gone.
function Measure-Sample([string]$Exe, [string]$Config) {
    $run = Join-Path $Config 'run'
    Remove-Item -Recurse -Force $run -ErrorAction SilentlyContinue
    # The hub this call starts can have started no earlier than this, and runs
    # from the generation copy under $Config.
    $asked = Get-Date
    $start = $null
    $hub = $null
    try {
        $start = Invoke-Alc $Exe $Config 'hub start'
        if ($start.Code -ne 0) { throw "hub start exited $($start.Code): $($start.Err)" }
        $record = $null
        $deadline = (Get-Date).AddSeconds(120)
        while (-not $record -and (Get-Date) -lt $deadline) {
            $file = Get-ChildItem -Path $run -Recurse -Filter 'hub.json' -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($file) { try { $record = Get-Content -Raw $file.FullName | ConvertFrom-Json } catch { $record = $null } }
            if (-not $record) { Start-Sleep -Milliseconds 100 }
        }
        if (-not $record) { throw 'the hub did not publish hub.json' }
        # A PID alone is reused by Windows within minutes. Adopted only if it
        # started after the `hub start` above and runs from under $Config;
        # held from here on, so the PID cannot change hands while it is.
        $hub = Find-BenchProcess -Id ([int]$record.pid) -NotBefore $asked -Root $Config -Label 'hub'
        if ($hub.Refused) { throw "hub.json names pid $($record.pid), which is not the hub this sample started: $($hub.Refused)" }
        [void]$script:Started.Add($hub)
    } catch {
        # A hub that came up without publishing hub.json, or under a PID this
        # could not adopt, is still this sample's: found by running from under
        # $Config and having started after the call, and stopped.
        Stop-SampleLeftovers $Config $asked
        throw
    }
    try {
        $token = (Get-Content -Raw (Get-ChildItem -Path $run -Recurse -Filter 'operator.token' | Select-Object -First 1).FullName).Trim()
        $handler = New-Object System.Net.Http.HttpClientHandler
        $client = New-Object System.Net.Http.HttpClient($handler)
        $client.Timeout = [TimeSpan]::FromSeconds(120)
        $client.DefaultRequestHeaders.Authorization = New-Object System.Net.Http.Headers.AuthenticationHeaderValue('Bearer', $token)
        # The hub is up once it answers; that is not timed.
        $null = $client.GetAsync("http://127.0.0.1:$($record.port)/api/sessions").GetAwaiter().GetResult()
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $response = $client.GetAsync("http://127.0.0.1:$($record.port)/api/usage/history?days=30&tz=UTC").GetAwaiter().GetResult()
        $null = $response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
        $sw.Stop()
        if ([int]$response.StatusCode -ne 200) { throw "history answered $([int]$response.StatusCode)" }
        $client.Dispose()
        return [math]::Round($sw.Elapsed.TotalMilliseconds, 1)
    }
    finally {
        $null = Invoke-Alc $Exe $Config 'hub stop'
        # Waited on through the held process, not its PID.
        $deadline = (Get-Date).AddSeconds(60)
        while ((Test-BenchProcessAlive $hub) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
        if (Test-BenchProcessAlive $hub) { throw "hub pid $($hub.Id) did not stop" }
    }
}

# Stops whatever runs from under $Config and started at or after $Since: a
# sample's hub that never published hub.json, or one this could not adopt.
function Stop-SampleLeftovers([string]$Config, [DateTime]$Since) {
    foreach ($found in @(Find-BenchProcessesUnder -Root $Config -NotBefore $Since)) {
        if ($found.Refused) { Write-Warning "left alone: $($found.Refused)"; continue }
        [void]$script:Started.Add($found)
        Write-Warning "stopping pid $($found.Id) ($($found.Label)), started for this sample: $(Stop-BenchProcess -Record $found)"
    }
}

New-Item -ItemType Directory -Force $Scratch | Out-Null
$Scratch = (Resolve-Path -LiteralPath $Scratch).Path
$runStart = Get-Date
$UsageHome = (Resolve-Path -LiteralPath $UsageHome).Path
$sandbox = New-BenchSandbox -Dir $Scratch -HomeDir $UsageHome
$saved = Set-BenchEnvironment $sandbox
$result = [ordered]@{ usage_home = $UsageHome; runs = $Runs; request = '/api/usage/history?days=30&tz=UTC'; started = (Get-Date).ToString('o') }
try {
    $unsafe = @(Get-BenchSafetyProblems)
    if ($unsafe.Count) { throw ("refusing to run: " + ($unsafe -join '; ')) }
    $result.spawn_start = Measure-SpawnBaseline
    $targets = Get-UsageChangeTargets $UsageHome
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    foreach ($spec in $Builds) {
        $name, $exe = $spec -split '=', 2
        $cfg = Join-Path $Scratch "hub-$stamp-$name"
        New-Item -ItemType Directory -Force $cfg | Out-Null
        # An ephemeral port, never the 8787 the owner's own hub listens on.
        Set-Content -Encoding ascii -Path (Join-Path $cfg 'remote.toml') -Value 'port = 0'
        $null = Measure-Sample $exe $cfg   # builds the parse cache
        $kept = Join-Path $cfg 'cache'
        $parse = @(foreach ($i in 1..$Runs) {
                Get-ChildItem -LiteralPath $kept -Filter 'usage-stats-*' -ErrorAction SilentlyContinue | Remove-Item -Force
                Measure-Sample $exe $cfg
            })
        $null = Measure-Sample $exe $cfg
        $unchanged = @(foreach ($i in 1..$Runs) { Measure-Sample $exe $cfg })
        try {
            $changed = @(foreach ($i in 1..$Runs) {
                    Add-UsageChanges $targets $UsageHome
                    Measure-Sample $exe $cfg
                })
        }
        finally { Undo-UsageChanges }
        $result[$name] = [ordered]@{ exe = $exe; parse_only = (Summarize $parse); unchanged = (Summarize $unchanged); changed = (Summarize $changed) }
        "{0,-8} parse-only {1,8} | unchanged {2,8} | changed {3,8}  (median ms)" -f $name, $result[$name].parse_only.median_ms, $result[$name].unchanged.median_ms, $result[$name].changed.median_ms
    }
    $result.spawn_end = Measure-SpawnBaseline
}
finally {
    Undo-UsageChanges
    Restore-BenchEnvironment $saved
    # Only a hub this run holds is stopped, through Stop-BenchProcess (start
    # time and path re-read just before); then anything else running from
    # under the scratch dir that started after this run did.
    $alive = @($script:Started | Where-Object { Test-BenchProcessAlive $_ })
    $stops = @()
    foreach ($held in $alive) {
        $outcome = Stop-BenchProcess -Record $held
        Write-Warning "stopping hub pid $($held.Id), which this run started: $outcome"
        $stops += "pid $($held.Id): $outcome"
    }
    foreach ($found in @(Find-BenchProcessesUnder -Root $Scratch -NotBefore $runStart)) {
        if ($found.Refused) { continue }
        $outcome = Stop-BenchProcess -Record $found
        Write-Warning "stopping pid $($found.Id) ($($found.Label)), which this run started: $outcome"
        $stops += "pid $($found.Id) ($($found.Label)): $outcome"
    }
    $result.cleanup = [ordered]@{
        started = @($script:Started | ForEach-Object { [ordered]@{ pid = $_.Id; start_utc = ([DateTime]::new($_.StartTicks, 'Utc')).ToString('o') } })
        alive_at_end = @($alive | ForEach-Object { $_.Id })
        stops = $stops
        still_alive_after = @($script:Started | Where-Object { Test-BenchProcessAlive $_ } | ForEach-Object { $_.Id })
    }
}
$json = $result | ConvertTo-Json -Depth 6
if ($Out) { $json | Out-File -Encoding utf8 $Out }
$json
