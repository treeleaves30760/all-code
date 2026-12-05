# Changes to a synthetic usage home as agents at work would leave them, and
# their undoing (WP8). Dot-sourced by usage-kept.ps1 and usage-same-output.ps1.
#
#   $targets = Get-UsageChangeTargets $UsageHome
#   Add-UsageChanges $targets $UsageHome    # 2 transcripts and 1 rollout grow, 1 transcript appears
#   Undo-UsageChanges                       # every touched file back to its length and time; added files gone
#
# Only ever point these at a throwaway home made by new-usage-home.ps1: they
# write into it. Callers undo in a `finally`, so an error leaves the home as
# it was found.

$script:UsageTouched = [ordered]@{}   # path -> @(length, LastWriteTimeUtc)
$script:UsageAdded = New-Object System.Collections.ArrayList
$script:UsageSerial = 0

function Get-UsageChangeTargets([string]$HomeDir) {
    $claude = @(Get-ChildItem -LiteralPath (Join-Path $HomeDir '.claude\projects') -Recurse -Filter *.jsonl | Sort-Object FullName)
    $codex = @(Get-ChildItem -LiteralPath (Join-Path $HomeDir '.codex\sessions') -Recurse -Filter *.jsonl | Sort-Object FullName)
    if ($claude.Count -lt 3 -or $codex.Count -lt 1) { throw "$HomeDir has too few history files" }
    # Fixed, spread-out choices, so every build sees the same changes.
    return @($claude[[int]($claude.Count / 3)].FullName, $claude[[int](2 * $claude.Count / 3)].FullName, $codex[[int]($codex.Count / 2)].FullName)
}

function Format-UsageStamp([DateTime]$t) { $t.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ss.fffZ') }

function Add-UsageChanges([string[]]$Targets, [string]$HomeDir) {
    $script:UsageSerial++
    $n = $script:UsageSerial
    $at = [DateTime]::UtcNow
    $utf8 = New-Object Text.UTF8Encoding($false)
    foreach ($path in $Targets) {
        if (-not $script:UsageTouched.Contains($path)) {
            $item = Get-Item -LiteralPath $path
            $script:UsageTouched[$path] = @($item.Length, $item.LastWriteTimeUtc)
        }
        if ($path -like '*\.claude\*') {
            $session = [IO.Path]::GetFileNameWithoutExtension($path)
            $tag = $session.Substring(0, [Math]::Min(8, $session.Length))
            $line = '{"type":"assistant","timestamp":"' + (Format-UsageStamp $at) + '","sessionId":"' + $session + '","requestId":"req_wp8bench' + $n + '_' + $tag + '","message":{"id":"msg_wp8bench' + $n + '_' + $tag + '","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","stop_reason":"end_turn","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":12,"cache_creation_input_tokens":300,"cache_read_input_tokens":40000,"output_tokens":800,"service_tier":"standard"}}}' + "`n"
        } else {
            $total = 900000000 + $n * 1000
            $line = '{"timestamp":"' + (Format-UsageStamp $at) + '","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":' + $total + ',"cached_input_tokens":' + ($total - 2000) + ',"output_tokens":' + (2000 + $n) + ',"reasoning_output_tokens":0,"total_tokens":' + ($total + 2000 + $n) + '},"last_token_usage":{"input_tokens":1000,"cached_input_tokens":900,"output_tokens":20,"reasoning_output_tokens":0,"total_tokens":1020},"model_context_window":272000}}}' + "`n"
        }
        [IO.File]::AppendAllText($path, $line, $utf8)
    }
    $dir = Join-Path $HomeDir '.claude\projects\bench-project-0'
    $session = 'wp8bench-' + [guid]::NewGuid().ToString()
    $file = Join-Path $dir "$session.jsonl"
    $text = New-Object Text.StringBuilder
    foreach ($i in 1..40) {
        $null = $text.Append('{"type":"assistant","timestamp":"' + (Format-UsageStamp $at.AddSeconds(-$i)) + '","sessionId":"' + $session + '","requestId":"req_' + $session + '_' + $i + '","message":{"id":"msg_' + $session + '_' + $i + '","type":"message","role":"assistant","model":"claude-opus-4-1-20250805","stop_reason":"end_turn","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":5,"cache_creation_input_tokens":100,"cache_read_input_tokens":30000,"output_tokens":400,"service_tier":"standard"}}}' + "`n")
    }
    [IO.File]::WriteAllText($file, $text.ToString(), $utf8)
    $null = $script:UsageAdded.Add($file)
}

function Undo-UsageChanges {
    foreach ($path in $script:UsageTouched.Keys) {
        $length, $time = $script:UsageTouched[$path]
        $stream = [IO.File]::Open($path, 'Open', 'Write', 'ReadWrite')
        try { $stream.SetLength($length) } finally { $stream.Dispose() }
        [IO.File]::SetLastWriteTimeUtc($path, $time)
    }
    foreach ($file in $script:UsageAdded) { Remove-Item -LiteralPath $file -Force -ErrorAction SilentlyContinue }
    $script:UsageTouched.Clear()
    $script:UsageAdded.Clear()
}
