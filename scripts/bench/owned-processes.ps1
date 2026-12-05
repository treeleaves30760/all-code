<#
.SYNOPSIS
The process-stopping rule of BenchSafety.ps1, for scripts that are not
PowerShell (the Node benchmarks and end-to-end checks).

.DESCRIPTION
A process is only ever stopped through proof that this run started it: a PID
adopted only if it started at or after the run did (and, given a root, runs
from under it), with its start time recorded then and re-read immediately
before the stop, which kills through the handle that pinned the PID. See
Stop-BenchProcess in BenchSafety.ps1. Never a bare PID.

Input is JSON in the environment variable OWNED_SPEC (no quoting through a
command line); output is one JSON document on stdout.

  -Action adopt   OWNED_SPEC = { since: <UTC ticks>, processes: [ { id, root?, label? } ] }
                  -> [ { id, label, startTicks, refused } ]
                  A process is adopted if it started at or after `since` and,
                  with `root`, its executable is under it.
  -Action stop    OWNED_SPEC = { processes: [ { id, startTicks, root?, label? } ] }
                  -> [ { id, label, outcome } ]  ('exited', 'stopped', 'refused: ...')
                  Stops each only if the PID still names the process with that
                  start time (and under `root`).
  -Action sweep   OWNED_SPEC = { since, root, inside: [dir...], self: <pid>, stop: bool }
                  -> [ { id, label, startTicks, outcome } ]
                  Every process that started at or after `since` and either runs
                  from under `root` or names one of the `inside` directories on
                  its command line, except `self` and its ancestors (which named
                  the root when they started this run) and this helper. With
                  `stop`, each is stopped as above; otherwise only listed.

UTC ticks are .NET DateTime ticks (100 ns since 0001-01-01): for a Unix time
in ms, ms * 10000 + 621355968000000000.
#>
param([Parameter(Mandatory = $true)][ValidateSet('adopt', 'stop', 'sweep')][string] $Action)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')

$spec = $env:OWNED_SPEC | ConvertFrom-Json
function Get-Since { return [DateTime]::new([long]$spec.since, [DateTimeKind]::Utc) }
function Get-Field($object, [string] $name) {
    if ($object.PSObject.Properties.Name -contains $name) { return $object.$name }
    return $null
}

$out = @()
switch ($Action) {
    'adopt' {
        foreach ($p in @($spec.processes)) {
            $record = Find-BenchProcess -Id ([int]$p.id) -NotBefore (Get-Since) -Root (Get-Field $p 'root') -Label (Get-Field $p 'label')
            $out += [ordered]@{ id = [int]$p.id; label = (Get-Field $p 'label'); startTicks = [string]$record.StartTicks; refused = $record.Refused }
        }
    }
    'stop' {
        foreach ($p in @($spec.processes)) {
            $ticks = [long]$p.startTicks
            # Adopted again under the recorded start time, then stopped by
            # Stop-BenchProcess, which re-reads it once more just before.
            $record = Find-BenchProcess -Id ([int]$p.id) -NotBefore ([DateTime]::new($ticks, [DateTimeKind]::Utc)) -StartTicks $ticks -Root (Get-Field $p 'root') -Label (Get-Field $p 'label')
            $outcome = if ($record.Refused -like 'pid * is not running') { 'exited' } else { Stop-BenchProcess -Record $record }
            $out += [ordered]@{ id = [int]$p.id; label = (Get-Field $p 'label'); outcome = $outcome }
        }
    }
    'sweep' {
        $root = [IO.Path]::GetFullPath([string]$spec.root)
        $inside = @(@(Get-Field $spec 'inside') | Where-Object { $_ } | ForEach-Object { [IO.Path]::GetFullPath([string]$_) })
        $all = @(Get-CimInstance Win32_Process)
        $byId = @{}
        foreach ($p in $all) { $byId[[int]$p.ProcessId] = $p }
        $skip = @{ ([int]$PID) = $true }
        $id = [int](Get-Field $spec 'self')
        while ($id -and $byId.ContainsKey($id) -and -not $skip.ContainsKey($id)) {
            $skip[$id] = $true
            $id = [int]$byId[$id].ParentProcessId
        }
        $since = Get-Since
        foreach ($p in $all) {
            if ($skip.ContainsKey([int]$p.ProcessId)) { continue }
            if (-not $p.CreationDate -or $p.CreationDate.ToUniversalTime() -lt $since) { continue }
            $exe = $p.ExecutablePath
            $line = $p.CommandLine
            $under = $exe -and (Test-BenchPathUnder $exe.Replace('\\?\', '') $root)
            $names = $line -and @($inside | Where-Object { $line.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 }).Count -gt 0
            if (-not ($under -or $names)) { continue }
            $ticks = $p.CreationDate.ToUniversalTime().Ticks
            $entry = [ordered]@{ id = [int]$p.ProcessId; label = $p.Name; startTicks = [string]$ticks; outcome = 'listed' }
            if ($spec.stop) {
                $record = Find-BenchProcess -Id ([int]$p.ProcessId) -NotBefore $since -StartTicks $ticks -Label $p.Name
                $entry.outcome = if ($record.Refused -like 'pid * is not running') { 'exited' } else { Stop-BenchProcess -Record $record }
            }
            $out += $entry
        }
    }
}
ConvertTo-Json -InputObject @($out) -Depth 4 -Compress
