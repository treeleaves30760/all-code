<#
.SYNOPSIS
  Writes a synthetic, deterministic Claude Code + Codex transcript set into a
  throwaway home, for benchmarking `alc usage` without the owner's real history.

.DESCRIPTION
  Layout (what alc reads when USERPROFILE/HOME, CLAUDE_CONFIG_DIR and CODEX_HOME
  point at -HomeDir; bench-cli.ps1 -UsageHome and usage-wp4.ps1 -UsageHome do that):

    <HomeDir>\.claude\projects\bench-project-<p>\<uuid>.jsonl
        user lines carrying -PadBytes of text (the bulk of a real transcript is
        prompts and tool output alc must skip), and assistant lines with a
        message id, request id, model and usage block;
    <HomeDir>\.codex\sessions\2026\<MM>\<DD>\rollout-<stamp>-<uuid>.jsonl
        session_meta, turn_context, then per turn a padded response_item and an
        event_msg token_count with cumulative and last usage.

  The defaults make about 3 GB and 240,000 usage records (the owner's real set,
  2026-12-04: 41 GB, 12,000 files, 340,000 records). Same parameters, same bytes.
  Refuses to write into the real profile or its .claude / .codex.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench\new-usage-home.ps1 -HomeDir C:\scratch\usage-home
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)] [string] $HomeDir,
    [int] $ClaudeFiles = 3000,
    [int] $CodexFiles = 3000,
    [int] $RecordsPerFile = 40,
    [int] $PadBytes = 12000,
    [int] $Projects = 60
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2

$HomeDir = [System.IO.Path]::GetFullPath($HomeDir).TrimEnd('\')
$real = [Environment]::GetFolderPath([Environment+SpecialFolder]::UserProfile).TrimEnd('\')
foreach ($forbidden in @($real, (Join-Path $real '.claude'), (Join-Path $real '.codex'))) {
    if ($HomeDir -ieq $forbidden) { throw "-HomeDir must be a throwaway directory, not $forbidden" }
}

if (-not ('AlcBenchUsageHome' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Text;

public static class AlcBenchUsageHome
{
    static readonly string[] ClaudeModels = { "claude-sonnet-4-5-20250929", "claude-opus-4-1-20250805", "claude-haiku-4-5-20251001" };
    static readonly string[] CodexModels = { "gpt-5-codex", "gpt-5.1-codex", "gpt-5" };
    static readonly DateTime Start = new DateTime(2026, 9, 1, 0, 0, 0, DateTimeKind.Utc);

    static string Uuid(Random r)
    {
        var b = new byte[16]; r.NextBytes(b);
        return new Guid(b).ToString();
    }

    static string Pad(Random r, int bytes)
    {
        // Plain words, so the line looks like prose or tool output, with JSON escapes now and then.
        const string words = "the quick brown fox jumps over a lazy dog while cargo builds release target and tests pass ";
        var sb = new StringBuilder(bytes + 64);
        int at = r.Next(words.Length);
        while (sb.Length < bytes)
        {
            sb.Append(words[at]);
            at = (at + 1) % words.Length;
            if (r.Next(400) == 0) sb.Append("\\n");
        }
        return sb.ToString();
    }

    static string Stamp(DateTime t) { return t.ToString("yyyy-MM-ddTHH:mm:ss.fffZ"); }

    public static long Write(string home, int claudeFiles, int codexFiles, int records, int pad, int projects)
    {
        long total = 0;
        var r = new Random(20261204);
        var utf8 = new UTF8Encoding(false);
        for (int f = 0; f < claudeFiles; f++)
        {
            string session = Uuid(r);
            string dir = Path.Combine(home, ".claude", "projects", "bench-project-" + (f % projects));
            Directory.CreateDirectory(dir);
            string path = Path.Combine(dir, session + ".jsonl");
            DateTime t = Start.AddMinutes(f * 43.0 % (90 * 24 * 60));
            string model = ClaudeModels[f % ClaudeModels.Length];
            using (var w = new StreamWriter(path, false, utf8, 1 << 16))
            {
                for (int i = 0; i < records; i++)
                {
                    t = t.AddSeconds(20 + r.Next(90));
                    w.Write("{\"type\":\"user\",\"timestamp\":\"" + Stamp(t) + "\",\"sessionId\":\"" + session +
                        "\",\"uuid\":\"" + Uuid(r) + "\",\"message\":{\"role\":\"user\",\"content\":\"" + Pad(r, pad) + "\"}}\n");
                    t = t.AddSeconds(5 + r.Next(30));
                    int input = 1 + r.Next(30), output = 50 + r.Next(2000), read = 20000 + r.Next(80000), create = r.Next(4000);
                    w.Write("{\"type\":\"assistant\",\"timestamp\":\"" + Stamp(t) + "\",\"sessionId\":\"" + session +
                        "\",\"requestId\":\"req_" + Uuid(r).Replace("-", "") + "\",\"uuid\":\"" + Uuid(r) +
                        "\",\"message\":{\"id\":\"msg_" + Uuid(r).Replace("-", "") + "\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"" + model +
                        "\",\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}],\"usage\":{\"input_tokens\":" + input +
                        ",\"cache_creation_input_tokens\":" + create + ",\"cache_read_input_tokens\":" + read +
                        ",\"output_tokens\":" + output + ",\"service_tier\":\"standard\"}}}\n");
                }
            }
            total += new FileInfo(path).Length;
        }
        for (int f = 0; f < codexFiles; f++)
        {
            string session = Uuid(r);
            DateTime t = Start.AddMinutes(f * 41.0 % (90 * 24 * 60));
            string dir = Path.Combine(home, ".codex", "sessions", t.ToString("yyyy"), t.ToString("MM"), t.ToString("dd"));
            Directory.CreateDirectory(dir);
            string path = Path.Combine(dir, "rollout-" + t.ToString("yyyy-MM-ddTHH-mm-ss") + "-" + session + ".jsonl");
            string model = CodexModels[f % CodexModels.Length];
            using (var w = new StreamWriter(path, false, utf8, 1 << 16))
            {
                w.Write("{\"timestamp\":\"" + Stamp(t) + "\",\"type\":\"session_meta\",\"payload\":{\"id\":\"" + session +
                    "\",\"timestamp\":\"" + Stamp(t) + "\",\"cwd\":\"C:\\\\bench\",\"originator\":\"codex_cli_rs\",\"cli_version\":\"0.128.0\",\"model_provider\":\"openai\"}}\n");
                w.Write("{\"timestamp\":\"" + Stamp(t) + "\",\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"" + Uuid(r) +
                    "\",\"cwd\":\"C:\\\\bench\",\"model\":\"" + model + "\",\"effort\":\"medium\"}}\n");
                long tin = 0, tcached = 0, tout = 0, treason = 0;
                for (int i = 0; i < records; i++)
                {
                    t = t.AddSeconds(20 + r.Next(90));
                    w.Write("{\"timestamp\":\"" + Stamp(t) + "\",\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"" + Pad(r, pad) + "\"}]}}\n");
                    t = t.AddSeconds(5 + r.Next(30));
                    long input = 20000 + r.Next(80000), cached = input - 1000 - r.Next(1000), output = 50 + r.Next(2000), reason = r.Next(500);
                    tin += input; tcached += cached; tout += output; treason += reason;
                    w.Write("{\"timestamp\":\"" + Stamp(t) + "\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":" + tin +
                        ",\"cached_input_tokens\":" + tcached + ",\"output_tokens\":" + tout + ",\"reasoning_output_tokens\":" + treason + ",\"total_tokens\":" + (tin + tout) +
                        "},\"last_token_usage\":{\"input_tokens\":" + input + ",\"cached_input_tokens\":" + cached + ",\"output_tokens\":" + output +
                        ",\"reasoning_output_tokens\":" + reason + ",\"total_tokens\":" + (input + output) + "},\"model_context_window\":272000}}}\n");
                }
            }
            total += new FileInfo(path).Length;
        }
        return total;
    }
}
'@
}

foreach ($sub in '.claude', '.codex') { New-Item -ItemType Directory -Force -Path (Join-Path $HomeDir $sub) | Out-Null }
$sw = [Diagnostics.Stopwatch]::StartNew()
$bytes = [AlcBenchUsageHome]::Write($HomeDir, $ClaudeFiles, $CodexFiles, $RecordsPerFile, $PadBytes, $Projects)
$sw.Stop()
$summary = [ordered]@{
    home           = $HomeDir
    claude_files   = $ClaudeFiles
    codex_files    = $CodexFiles
    records        = ($ClaudeFiles + $CodexFiles) * $RecordsPerFile
    bytes          = $bytes
    gib            = [math]::Round($bytes / 1GB, 2)
    seconds        = [math]::Round($sw.Elapsed.TotalSeconds, 1)
    parameters     = "RecordsPerFile=$RecordsPerFile PadBytes=$PadBytes Projects=$Projects (deterministic)"
}
$summary | ConvertTo-Json | Out-File -Encoding utf8 (Join-Path $HomeDir 'usage-home.json')
$summary | ConvertTo-Json
