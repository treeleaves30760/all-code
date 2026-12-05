<#
.SYNOPSIS
Measures the hub's page-facing hot paths: the polled JSON routes, a full page
asset load and reload, output-to-WebSocket latency, and idle CPU.

.DESCRIPTION
Self-contained and Windows PowerShell 5.1 compatible. It:

  1. records this machine's process-spawn baseline (cmd.exe /c exit);
  2. compiles a stub agent (C#, via Add-Type) that prints a QueryPerformanceCounter
     stamp per line when it is sent "g", and otherwise sits idle on stdin;
  3. starts a hub with a THROWAWAY --config-dir and a throwaway home directory
     (USERPROFILE/HOME/CODEX_HOME/CLAUDE_CONFIG_DIR), so nothing under the real
     config directory or the real agent logins is read or written;
  4. opens -Sessions sessions with `alc share pi`, each in its own hidden console,
     with ALC_PI_BIN pointing at the stub, and every other ALC_*_BIN and
     ALC_PAIRMUX pointing at the refusing stub of StubAgent.cs (BenchSafety.ps1):
     no real agent is ever started. Before the hub starts, the environment is
     checked (Get-BenchSafetyProblems); if any override is missing or is the
     real tool, or a home is the real profile, the run refuses to start;
  5. measures, and writes one JSON document to -Out;
  6. stops the hub with --drain, then stops anything it started that is still
     alive, and verifies every process it started is gone. A process is only
     ever stopped through proof that this run started it (Stop-BenchProcess in
     BenchSafety.ps1): the object Start-Process handed back for a share client;
     for the hub, whose PID comes from hub.json, the process adopted right after
     reading it - started after this script did, running from under the run's
     config dir; for a leftover found by listing, the same two checks, re-read
     immediately before the stop. Never a bare PID.

Run it once per build, e.g.

  .\bench-hub.ps1 -Alc C:\path\to\base\alc.exe -Label base -Out baseline\hub-base.json
  .\bench-hub.ps1 -Alc C:\path\to\new\alc.exe  -Label wp3  -Out baseline\hub-wp3.json

Timings on a machine whose process creation is slow are dominated by that
slowness wherever a process is spawned; the JSON carries the spawn baseline
so the numbers can be read against it. None of the measured paths spawns a
process.
#>
param(
    [Parameter(Mandatory = $true)][string]$Alc,
    [string]$Label = 'run',
    [string]$Out,
    [string]$Scratch = (Join-Path $env:TEMP 'alc-bench-hub'),
    [int]$Sessions = 10,
    [int]$Polls = 40,
    [int]$Reloads = 7,
    [int]$Ticks = 80,
    [int]$TickMs = 40,
    [int]$IdleSeconds = 30,
    [int]$StartupSeconds = 300
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$Alc = (Resolve-Path $Alc).Path
# Nothing this run starts can have started before this.
$runStart = Get-Date
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$root = Join-Path $Scratch "bench-$Label-$stamp"
$cfg = Join-Path $root 'config'
$homeDir = Join-Path $root 'home'
$work = Join-Path $root 'work'
New-Item -ItemType Directory -Force -Path $cfg, $homeDir, $work | Out-Null
# An ephemeral port, never the default 8787 the owner's own hub listens on.
Set-Content -Encoding ascii -Path (Join-Path $cfg 'remote.toml') -Value 'port = 0'

Add-Type -AssemblyName System.Net.Http
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')
$freq = [double][Diagnostics.Stopwatch]::Frequency

function Get-Median([double[]]$values) {
    if (-not $values -or $values.Count -eq 0) { return $null }
    $sorted = $values | Sort-Object
    $n = $sorted.Count
    if ($n % 2 -eq 1) { return [double]$sorted[($n - 1) / 2] }
    return ([double]$sorted[$n / 2 - 1] + [double]$sorted[$n / 2]) / 2
}

function Get-Percentile([double[]]$values, [double]$p) {
    if (-not $values -or $values.Count -eq 0) { return $null }
    $sorted = @($values | Sort-Object)
    $index = [Math]::Ceiling($p * $sorted.Count) - 1
    if ($index -lt 0) { $index = 0 }
    return [double]$sorted[[int]$index]
}

function Round3($value) {
    if ($null -eq $value) { return $null }
    return [Math]::Round([double]$value, 3)
}

# ------------------------------------------------------------ spawn baseline

function Measure-Spawn([int]$count) {
    $times = @()
    for ($i = 0; $i -lt $count; $i++) {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $info = New-Object Diagnostics.ProcessStartInfo 'cmd.exe', '/c exit'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $process = [Diagnostics.Process]::Start($info)
        $process.WaitForExit()
        $sw.Stop()
        $times += $sw.Elapsed.TotalMilliseconds
    }
    return [ordered]@{
        command = 'cmd.exe /c exit'
        samples = $count
        median_ms = Round3 (Get-Median $times)
        max_ms = Round3 (($times | Measure-Object -Maximum).Maximum)
        min_ms = Round3 (($times | Measure-Object -Minimum).Minimum)
    }
}

# ------------------------------------------------------------- stub agent

$stubSource = @'
using System;
using System.Diagnostics;
using System.Threading;

public static class AlcBenchStub {
    public static void Main(string[] args) {
        int ticks = 80;
        int interval = 40;
        int parsed;
        string t = Environment.GetEnvironmentVariable("ALC_BENCH_TICKS");
        string i = Environment.GetEnvironmentVariable("ALC_BENCH_TICK_MS");
        if (t != null && int.TryParse(t, out parsed)) ticks = parsed;
        if (i != null && int.TryParse(i, out parsed)) interval = parsed;
        Console.Out.Write("alc bench stub ready\r\n");
        Console.Out.Flush();
        while (true) {
            string line = Console.ReadLine();
            if (line == null) { Thread.Sleep(Timeout.Infinite); }
            if (line.Trim() == "g") {
                for (int n = 0; n < ticks; n++) {
                    Console.Out.Write("T" + Stopwatch.GetTimestamp().ToString() + "E\r\n");
                    Console.Out.Flush();
                    Thread.Sleep(interval);
                }
                Console.Out.Write("bench-done\r\n");
                Console.Out.Flush();
            }
        }
    }
}
'@

$stubExe = Join-Path $root 'alc-bench-stub.exe'
Add-Type -TypeDefinition $stubSource -OutputAssembly $stubExe -OutputType ConsoleApplication

# ------------------------------------------------------------- environment

$savedEnv = @{}
function Set-ScopedEnv([string]$name, [string]$value) {
    if (-not $savedEnv.ContainsKey($name)) {
        $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    }
    [Environment]::SetEnvironmentVariable($name, $value, 'Process')
}

# Records (BenchSafety.ps1) of every process this run started and holds.
$started = New-Object System.Collections.ArrayList
$hubRecord = $null
$result = [ordered]@{
    label = $Label
    alc = $Alc
    alc_version = ''
    when = (Get-Date).ToString('o')
    machine = $env:COMPUTERNAME
    sessions = $Sessions
}

function Invoke-Alc([string[]]$arguments, [int]$timeoutSeconds = 120) {
    $info = New-Object Diagnostics.ProcessStartInfo $Alc
    $info.Arguments = (@('--config-dir', ('"' + $cfg + '"')) + $arguments) -join ' '
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($timeoutSeconds * 1000)) {
        try { $process.Kill() } catch { }
        throw "alc $($arguments -join ' ') did not finish in $timeoutSeconds s"
    }
    return [pscustomobject]@{ Code = $process.ExitCode; Out = $stdout.Result; Err = $stderr.Result }
}

function New-Client([string]$token) {
    $handler = New-Object System.Net.Http.HttpClientHandler
    $handler.UseCookies = $false
    $handler.AutomaticDecompression = [System.Net.DecompressionMethods]::None
    $client = New-Object System.Net.Http.HttpClient($handler)
    $client.Timeout = [TimeSpan]::FromSeconds(60)
    if ($token) {
        $client.DefaultRequestHeaders.Authorization =
            New-Object System.Net.Http.Headers.AuthenticationHeaderValue('Bearer', $token)
    }
    return $client
}

# One GET. Sends If-None-Match when given one; returns status, body bytes,
# the ETag and the elapsed time.
function Invoke-Get($client, [string]$url, [string]$etag) {
    $request = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::Get, $url)
    $request.Headers.Connection.Add('keep-alive')
    if ($etag) { [void]$request.Headers.TryAddWithoutValidation('If-None-Match', $etag) }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $response = $client.SendAsync($request).GetAwaiter().GetResult()
    $body = $response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
    $sw.Stop()
    $tag = $null
    if ($response.Headers.ETag) { $tag = $response.Headers.ETag.ToString() }
    $connection = ''
    if ($response.Headers.Connection) { $connection = ($response.Headers.Connection -join ',') }
    $cache = ''
    if ($response.Headers.CacheControl) { $cache = $response.Headers.CacheControl.ToString() }
    $status = [int]$response.StatusCode
    $response.Dispose()
    return [pscustomobject]@{
        Status = $status
        Bytes = $body.Length
        Body = $body
        ETag = $tag
        Ms = $sw.Elapsed.TotalMilliseconds
        Connection = $connection
        Cache = $cache
    }
}

# What the page does on its timer: ask again, with the validator it holds.
function Measure-Poll($client, [string]$url, [int]$count) {
    $cold = Invoke-Get $client $url $null
    if ($cold.Status -ne 200) { throw "GET $url answered $($cold.Status)" }
    $etag = $cold.ETag
    $times = @(); $bytes = @(); $notModified = 0
    for ($i = 0; $i -lt $count; $i++) {
        $answer = Invoke-Get $client $url $etag
        $times += $answer.Ms
        $bytes += $answer.Bytes
        if ($answer.Status -eq 304) { $notModified++ }
        elseif ($answer.Status -eq 200) { $etag = $answer.ETag }
        else { throw "GET $url answered $($answer.Status)" }
    }
    return [ordered]@{
        full_body_bytes = $cold.Bytes
        full_ms = Round3 $cold.Ms
        etag = [bool]$cold.ETag
        polls = $count
        poll_median_ms = Round3 (Get-Median $times)
        poll_p90_ms = Round3 (Get-Percentile $times 0.9)
        poll_median_body_bytes = Get-Median $bytes
        poll_total_body_bytes = ($bytes | Measure-Object -Sum).Sum
        not_modified = $notModified
        connection_header = $cold.Connection
    }
}

$assetPaths = @('/', '/assets/app.css', '/assets/xterm.css', '/assets/core.js', '/assets/xterm.js',
    '/assets/addon-fit.js', '/assets/shell.js', '/assets/layout.js', '/assets/studio.js',
    '/assets/dashboard.js', '/assets/app.js')

function Measure-Assets([string]$base, [int]$reloads) {
    # First load: a fresh client, so fresh connections, and no validators.
    $client = New-Client $null
    $etags = @{}
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $firstBytes = 0
    $cache = ''
    foreach ($path in $assetPaths) {
        $answer = Invoke-Get $client ($base + $path) $null
        if ($answer.Status -ne 200) { throw "GET $path answered $($answer.Status)" }
        $firstBytes += $answer.Bytes
        $etags[$path] = $answer.ETag
        $cache = $answer.Cache
    }
    $sw.Stop()
    $first = $sw.Elapsed.TotalMilliseconds

    # Reloads: what a browser does with what it was told. no-store means
    # fetching everything again; no-cache plus an ETag means asking whether
    # it changed.
    $times = @(); $bytes = @(); $notModified = 0
    for ($r = 0; $r -lt $reloads; $r++) {
        $total = 0
        $sw = [Diagnostics.Stopwatch]::StartNew()
        foreach ($path in $assetPaths) {
            $tag = $null
            if ($cache -notmatch 'no-store') { $tag = $etags[$path] }
            $answer = Invoke-Get $client ($base + $path) $tag
            $total += $answer.Bytes
            if ($answer.Status -eq 304) { $notModified++ }
            elseif ($answer.Status -ne 200) { throw "GET $path answered $($answer.Status)" }
        }
        $sw.Stop()
        $times += $sw.Elapsed.TotalMilliseconds
        $bytes += $total
    }
    $client.Dispose()

    # More first loads, each with a fresh client: one sample of a few ms is
    # mostly noise (the 2026-12-04 healthy set read 8.4 / 11.6 / 18.3 ms for
    # three single samples of two builds). first_load_ms stays the first
    # sample - the hub's first page ever - for comparison with older files.
    $firsts = @($first)
    for ($r = 1; $r -lt $reloads; $r++) {
        $fresh = New-Client $null
        $sw = [Diagnostics.Stopwatch]::StartNew()
        foreach ($path in $assetPaths) {
            $answer = Invoke-Get $fresh ($base + $path) $null
            if ($answer.Status -ne 200) { throw "GET $path answered $($answer.Status)" }
        }
        $sw.Stop()
        $firsts += $sw.Elapsed.TotalMilliseconds
        $fresh.Dispose()
    }
    return [ordered]@{
        assets = $assetPaths.Count
        cache_control = $cache
        first_load_ms = Round3 $first
        first_load_samples = $firsts.Count
        first_load_median_ms = Round3 (Get-Median $firsts)
        first_load_bytes = $firstBytes
        reloads = $reloads
        reload_median_ms = Round3 (Get-Median $times)
        reload_median_bytes = Get-Median $bytes
        reload_not_modified = $notModified
    }
}

# ------------------------------------------------------------- websocket

$script:pending = $null
$script:wsBuffer = New-Object byte[] 262144

function Receive-Frame($ws, [int]$timeoutMs) {
    $stream = New-Object IO.MemoryStream
    while ($true) {
        if ($null -eq $script:pending) {
            $segment = New-Object 'System.ArraySegment[byte]' -ArgumentList (, $script:wsBuffer)
            $script:pending = $ws.ReceiveAsync($segment, [Threading.CancellationToken]::None)
        }
        if (-not $script:pending.Wait($timeoutMs)) { return $null }
        $at = [Diagnostics.Stopwatch]::GetTimestamp()
        $received = $script:pending.Result
        $script:pending = $null
        if ($received.MessageType -eq [Net.WebSockets.WebSocketMessageType]::Close) {
            return [pscustomobject]@{ Kind = 'close'; Bytes = $null; At = $at }
        }
        $stream.Write($script:wsBuffer, 0, $received.Count)
        if ($received.EndOfMessage) {
            $kind = 'text'
            if ($received.MessageType -eq [Net.WebSockets.WebSocketMessageType]::Binary) { $kind = 'binary' }
            return [pscustomobject]@{ Kind = $kind; Bytes = $stream.ToArray(); At = $at }
        }
    }
}

function Send-Text($ws, [string]$text) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($text)
    $segment = New-Object 'System.ArraySegment[byte]' -ArgumentList (, $bytes)
    $ws.SendAsync($segment, [Net.WebSockets.WebSocketMessageType]::Text, $true,
        [Threading.CancellationToken]::None).Wait()
}

function Open-Viewer([int]$port, [string]$session, [string]$token) {
    $ws = New-Object Net.WebSockets.ClientWebSocket
    $ws.Options.SetRequestHeader('Origin', "http://127.0.0.1:$port")
    $ws.Options.KeepAliveInterval = [TimeSpan]::Zero
    $uri = New-Object Uri("ws://127.0.0.1:$port/ws?session=$session")
    $ws.ConnectAsync($uri, [Threading.CancellationToken]::None).Wait()
    Send-Text $ws ('{"t":"auth","token":"' + $token + '","cols":100,"rows":30}')
    return $ws
}

# ------------------------------------------------------------------- run

try {
    $result.spawn_baseline = Measure-Spawn 7
    Write-Host "spawn baseline: median $($result.spawn_baseline.median_ms) ms, max $($result.spawn_baseline.max_ms) ms"

    Set-ScopedEnv 'ALC_CONFIG_DIR' $cfg
    # Every other agent and pairmux: the refusing stub; the homes: throwaway.
    $sandbox = New-BenchSandbox -Dir $root -HomeDir $homeDir
    foreach ($name in @($sandbox.Keys)) {
        $value = [string]$sandbox[$name]
        if ($value -eq '') { $value = $null }
        Set-ScopedEnv $name $value
    }
    foreach ($sub in '.claude', '.codex') { New-Item -ItemType Directory -Force -Path (Join-Path $homeDir $sub) | Out-Null }
    Set-ScopedEnv 'ALC_PI_BIN' $stubExe
    Set-ScopedEnv 'ALC_BENCH_TICKS' "$Ticks"
    Set-ScopedEnv 'ALC_BENCH_TICK_MS' "$TickMs"
    $unsafe = @(Get-BenchSafetyProblems)
    if ($unsafe.Count) {
        throw ("refusing to start a hub: this environment could start a real tool or read a real home:`n  " + ($unsafe -join "`n  "))
    }
    $result.sandbox = [ordered]@{ stubs = (Join-Path $root 'stubs'); pi = $stubExe; home = $homeDir }

    $version = Invoke-Alc @('--version') 120
    $result.alc_version = $version.Out.Trim()

    # The first `alc share` starts the hub itself, in the runtime that alc
    # would use (a generation copy under the config dir); starting one by
    # hand would put a second hub in another runtime.
    $deadline = (Get-Date).AddSeconds($StartupSeconds)
    $shareArgs = @('--config-dir', ('"' + $cfg + '"'), 'share', 'pi')
    $client = Start-Process -FilePath $Alc -WorkingDirectory $work -WindowStyle Hidden -PassThru -ArgumentList $shareArgs
    [void]$started.Add((New-BenchProcessRecord -Process $client -Label 'share client'))
    $record = $null
    while ((Get-Date) -lt $deadline) {
        $file = Get-ChildItem -Path (Join-Path $cfg 'run') -Recurse -Filter 'hub.json' -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if ($file) {
            try { $record = Get-Content -Raw $file.FullName | ConvertFrom-Json } catch { $record = $null }
            if ($record) { break }
        }
        Start-Sleep -Milliseconds 250
    }
    if (-not $record) { throw 'the hub did not publish hub.json in time' }
    $port = [int]$record.port
    $hubPid = [int]$record.pid
    # Adopted at once, while hub.json is fresh: a hub.json left by a hub that
    # has since died names a PID Windows may have handed to anything.
    $hubRecord = Find-BenchProcess -Id $hubPid -NotBefore $runStart -Root $cfg -Label 'hub'
    if ($hubRecord.Refused) { throw "hub.json names pid ${hubPid}, which is not this run's hub: $($hubRecord.Refused)" }
    [void]$started.Add($hubRecord)
    $tokenFile = Get-ChildItem -Path (Join-Path $cfg 'run') -Recurse -Filter 'operator.token' | Select-Object -First 1
    $token = (Get-Content -Raw $tokenFile.FullName).Trim()
    $base = "http://127.0.0.1:$port"
    Write-Host "hub pid $hubPid on port $port"

    $api = New-Client $token
    for ($i = 1; $i -lt $Sessions; $i++) {
        $client = Start-Process -FilePath $Alc -WorkingDirectory $work -WindowStyle Hidden -PassThru -ArgumentList $shareArgs
        [void]$started.Add((New-BenchProcessRecord -Process $client -Label 'share client'))
    }
    $cards = @()
    while ((Get-Date) -lt $deadline) {
        $answer = Invoke-Get $api "$base/api/sessions" $null
        $cards = @(([Text.Encoding]::UTF8.GetString($answer.Body) | ConvertFrom-Json) | ForEach-Object { $_ })
        $running = @($cards | Where-Object { $_.state -eq 'running' })
        if ($running.Count -ge $Sessions) { break }
        Start-Sleep -Milliseconds 500
    }
    if (@($cards | Where-Object { $_.state -eq 'running' }).Count -lt $Sessions) {
        throw "only $($cards.Count) of $Sessions sessions came up"
    }
    Write-Host "$Sessions sessions running"
    # Let the stubs print their banner and the sessions settle.
    Start-Sleep -Seconds 3

    $result.api_sessions = Measure-Poll $api "$base/api/sessions" $Polls
    $result.api_web = Measure-Poll $api "$base/api/web" $Polls
    $result.assets = Measure-Assets $base $Reloads
    $api.Dispose()

    # Output-to-frame latency: one viewer, one stub told to print stamps.
    $target = $cards[0].id
    $ws = Open-Viewer $port $target $token
    $hello = Receive-Frame $ws 30000
    if (-not $hello -or $hello.Kind -ne 'text') { throw 'no hello frame' }
    [void](Receive-Frame $ws 30000)   # the catch-up snapshot
    # Drain whatever else is already queued.
    while ($true) {
        $frame = Receive-Frame $ws 500
        if (-not $frame) { break }
    }
    Send-Text $ws '{"t":"input","data":"g\r"}'
    $latencies = @()
    $frames = 0
    $seen = @{}
    $ending = (Get-Date).AddSeconds(60 + $Ticks * $TickMs / 1000)
    $done = $false
    while (-not $done -and (Get-Date) -lt $ending) {
        $frame = Receive-Frame $ws 10000
        if (-not $frame) { break }
        if ($frame.Kind -ne 'binary') { continue }
        $frames++
        $text = [Text.Encoding]::ASCII.GetString($frame.Bytes, 9, $frame.Bytes.Length - 9)
        foreach ($match in [regex]::Matches($text, 'T(\d{6,})E')) {
            $stampValue = [int64]$match.Groups[1].Value
            if ($seen.ContainsKey($stampValue)) { continue }
            $seen[$stampValue] = $true
            $latencies += ($frame.At - $stampValue) * 1000.0 / $freq
        }
        if ($text -match 'bench-done') { $done = $true }
    }
    $result.ws_latency = [ordered]@{
        stamps_sent = $Ticks
        stamps_seen = $latencies.Count
        frames = $frames
        median_ms = Round3 (Get-Median $latencies)
        p90_ms = Round3 (Get-Percentile $latencies 0.9)
        max_ms = Round3 (($latencies | Measure-Object -Maximum).Maximum)
        min_ms = Round3 (($latencies | Measure-Object -Minimum).Minimum)
    }
    Write-Host "ws latency: median $($result.ws_latency.median_ms) ms, p90 $($result.ws_latency.p90_ms) ms ($($latencies.Count) stamps)"

    # Idle: every session quiet, this one page connection open.
    Start-Sleep -Seconds 2
    $hub = $hubRecord.Process
    $hub.Refresh()
    $cpuBefore = $hub.TotalProcessorTime.TotalMilliseconds
    $threadsBefore = $hub.Threads.Count
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds $IdleSeconds
    $sw.Stop()
    $hub.Refresh()
    $cpuAfter = $hub.TotalProcessorTime.TotalMilliseconds
    $result.idle = [ordered]@{
        seconds = Round3 $sw.Elapsed.TotalSeconds
        sessions = $Sessions
        page_connections = 1
        hub_cpu_ms = Round3 ($cpuAfter - $cpuBefore)
        hub_cpu_ms_per_s = Round3 (($cpuAfter - $cpuBefore) / $sw.Elapsed.TotalSeconds)
        hub_threads = $hub.Threads.Count
        hub_threads_before = $threadsBefore
    }
    Write-Host "idle: hub CPU $($result.idle.hub_cpu_ms) ms over $($result.idle.seconds) s"
    try {
        $ws.CloseAsync([Net.WebSockets.WebSocketCloseStatus]::NormalClosure, 'done',
            [Threading.CancellationToken]::None).Wait(5000) | Out-Null
    } catch { }
    $ws.Dispose()
}
finally {
    # Stop only what this run started, and prove it is gone.
    try {
        $stopped = Invoke-Alc @('hub', 'stop', '--drain') 120
        Write-Host "hub stop --drain: exit $($stopped.Code) $($stopped.Out.Trim()) $($stopped.Err.Trim())"
    } catch { Write-Warning $_ }
    # Waited on through the objects this run holds, never by PID.
    $deadline = (Get-Date).AddSeconds(60)
    foreach ($held in @($started)) {
        while ((Test-BenchProcessAlive $held) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 250 }
    }
    $stops = @()
    foreach ($held in @($started)) {
        if (Test-BenchProcessAlive $held) {
            $outcome = Stop-BenchProcess -Record $held
            Write-Warning "stopping pid $($held.Id) ($($held.Label)), which this run started: $outcome"
            $stops += "pid $($held.Id) ($($held.Label)): $outcome"
        }
    }
    # Anything whose executable lives under this run's own directory - the
    # stubs, and the generation copy of alc the hub runs from - and that
    # started after this run did. The listing is slow, so each is re-checked
    # (start time, path) immediately before it is stopped.
    foreach ($found in @(Find-BenchProcessesUnder -Root $root -NotBefore $runStart)) {
        if ($found.Refused) { Write-Warning "left alone: $($found.Refused)"; continue }
        $outcome = Stop-BenchProcess -Record $found
        Write-Warning "stopping pid $($found.Id) ($($found.Label)), which this run started: $outcome"
        $stops += "pid $($found.Id) ($($found.Label)): $outcome"
    }
    Start-Sleep -Seconds 1
    $alive = @($started | Where-Object { Test-BenchProcessAlive $_ } | ForEach-Object { $_.Id })
    $alive += @(Find-BenchProcessesUnder -Root $root -NotBefore $runStart | Where-Object { -not $_.Refused } | ForEach-Object { $_.Id })
    $result.cleanup = [ordered]@{
        started = @($started | ForEach-Object { [ordered]@{ pid = $_.Id; label = $_.Label; start_utc = ([DateTime]::new($_.StartTicks, 'Utc')).ToString('o') } })
        stops = @($stops)
        still_alive = @($alive)
    }
    foreach ($name in @($savedEnv.Keys)) {
        [Environment]::SetEnvironmentVariable($name, $savedEnv[$name], 'Process')
    }
    if ($Out) {
        $directory = Split-Path -Parent $Out
        if ($directory) { New-Item -ItemType Directory -Force -Path $directory | Out-Null }
        $result | ConvertTo-Json -Depth 6 | Out-File -Encoding utf8 $Out
    }
    $result | ConvertTo-Json -Depth 6
}
