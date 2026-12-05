<#
.SYNOPSIS
Proves the process-stopping rule in BenchSafety.ps1 (Stop-BenchProcess and
the functions that make its records), and the APPDATA/LOCALAPPDATA sandbox.

.DESCRIPTION
Every process this test aims at is one it started itself: a small sleeper
compiled into -Scratch, and ping.exe from System32 for a program outside the
run directory. It never aims anything at a process it did not start. Checks:

  1. a process this run started is stopped (held record);
  2. a PID adopted second-hand (Find-BenchProcess, as from a hub.json) with
     its executable under the run directory is stopped;
  3. a record whose start time does not match - recorded wrong on purpose for
     a process this run started - is refused, and the process is left alone;
  4. a process whose executable is outside the run directory is refused, by
     Find-BenchProcess and by Stop-BenchProcess;
  5. a PID that started before -NotBefore is not adopted;
  6. Find-BenchProcessesUnder finds exactly this run's processes under the root;
  7. New-BenchSandbox sets APPDATA and LOCALAPPDATA under the sandbox, and
     Get-BenchSafetyProblems flags them when they are unset or the real ones.

At the end every process it started is checked gone by PID and start time.
Exits 0 when every check passed.

  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench\test-bench-safety.ps1 -Scratch <empty dir>
#>
param([string]$Scratch = (Join-Path $env:TEMP ("alc-bench-safety-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))))

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
. (Join-Path $PSScriptRoot 'BenchSafety.ps1')

$Scratch = [IO.Path]::GetFullPath($Scratch)
New-Item -ItemType Directory -Force -Path $Scratch | Out-Null
$runStart = Get-Date
$failures = New-Object System.Collections.ArrayList
$mine = New-Object System.Collections.ArrayList   # every process this test started: [Process]

function Check([string]$name, [bool]$ok, [string]$detail) {
    if ($ok) { Write-Host "ok    $name" } else { Write-Host "FAIL  $name - $detail"; [void]$failures.Add($name) }
}

# A program under the run directory that waits two minutes and does nothing.
$sleeperDir = Join-Path $Scratch 'run'
New-Item -ItemType Directory -Force -Path $sleeperDir | Out-Null
$sleeper = Join-Path $sleeperDir 'bench-sleeper.exe'
if (-not (Test-Path $sleeper)) {
    Add-Type -OutputAssembly $sleeper -OutputType ConsoleApplication -TypeDefinition @'
public static class BenchSleeper { public static void Main() { System.Threading.Thread.Sleep(120000); } }
'@
}
$ping = Join-Path $env:SystemRoot 'System32\PING.EXE'

function Start-Mine([string]$file, [string]$arguments) {
    $info = New-Object Diagnostics.ProcessStartInfo $file
    if ($arguments) { $info.Arguments = $arguments }
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $process = [Diagnostics.Process]::Start($info)
    [void]$mine.Add($process)
    return $process
}

try {
    # 1. Held record: stopped.
    $p = Start-Mine $sleeper ''
    $record = New-BenchProcessRecord -Process $p -Root $sleeperDir -NotBefore $runStart
    $outcome = Stop-BenchProcess -Record $record
    Check 'a process this run started is stopped' ($outcome -eq 'stopped' -and $p.HasExited) "outcome '$outcome', exited $($p.HasExited)"
    $again = Stop-BenchProcess -Record $record
    Check 'stopping it again is a no-op' ($again -eq 'exited') "outcome '$again'"

    # 2. Adopted by PID (as from a hub.json): stopped.
    $p = Start-Mine $sleeper ''
    $adopted = Find-BenchProcess -Id $p.Id -NotBefore $runStart -Root $sleeperDir
    Check 'a PID of this run under the run directory is adopted' (-not $adopted.Refused) "$($adopted.Refused)"
    $outcome = Stop-BenchProcess -Record $adopted
    $p.WaitForExit(10000) | Out-Null
    Check 'an adopted PID is stopped' ($outcome -eq 'stopped' -and $p.HasExited) "outcome '$outcome'"

    # 3. Wrong start time recorded: refused, process left running.
    $p = Start-Mine $sleeper ''
    $record = New-BenchProcessRecord -Process $p -Root $sleeperDir
    $wrong = $record.PSObject.Copy()
    $wrong.StartTicks = $record.StartTicks - [TimeSpan]::FromSeconds(5).Ticks
    $outcome = Stop-BenchProcess -Record $wrong
    Start-Sleep -Milliseconds 300
    Check 'a record whose start time does not match is refused' ($outcome -like 'refused:*start*' -and -not $p.HasExited) "outcome '$outcome', exited $($p.HasExited)"
    $listed = Find-BenchProcess -Id $p.Id -NotBefore $runStart -StartTicks $wrong.StartTicks
    Check 'a listed start time that does not match is not adopted' ([bool]$listed.Refused) 'adopted'
    $outcome = Stop-BenchProcess -Record $record
    Check '... and the right record stops it' ($outcome -eq 'stopped') "outcome '$outcome'"

    # 4. Outside the run directory: refused both ways.
    $p = Start-Mine $ping '-n 120 127.0.0.1'
    $found = Find-BenchProcess -Id $p.Id -NotBefore $runStart -Root $sleeperDir
    Check 'a PID running from outside the run directory is not adopted' ($found.Refused -like '*not under*') "refused '$($found.Refused)'"
    $record = New-BenchProcessRecord -Process $p -Root $sleeperDir
    $outcome = Stop-BenchProcess -Record $record
    Start-Sleep -Milliseconds 300
    Check 'a record whose program is outside the run directory is refused' ($outcome -like 'refused:*not under*' -and -not $p.HasExited) "outcome '$outcome'"
    $outcome = Stop-BenchProcess -Record (New-BenchProcessRecord -Process $p)
    Check '... and a held record without a root stops it' ($outcome -eq 'stopped') "outcome '$outcome'"

    # 5. Started before the run's own start: not adopted.
    $p = Start-Mine $sleeper ''
    $later = (Get-Date).AddSeconds(5)
    $found = Find-BenchProcess -Id $p.Id -NotBefore $later -Root $sleeperDir
    Check 'a PID that started before the run is not adopted' ($found.Refused -like '*before this run*') "refused '$($found.Refused)'"
    $held = New-BenchProcessRecord -Process $p -NotBefore $later
    Check 'nor recorded from a held object' ([bool]$held.Refused) 'recorded'

    # 6. The listing: this run's sleeper (from step 5, still running) and nothing else.
    $listed = @(Find-BenchProcessesUnder -Root $sleeperDir -NotBefore $runStart | Where-Object { -not $_.Refused })
    $ids = @($listed | ForEach-Object { $_.Id })
    Check 'the listing under the run directory finds only this run''s process' ($ids.Count -eq 1 -and $ids[0] -eq $p.Id) "found $($ids -join ',') expected $($p.Id)"
    foreach ($r in $listed) {
        $outcome = Stop-BenchProcess -Record $r
        Check "a listed process is stopped (pid $($r.Id))" ($outcome -eq 'stopped') "outcome '$outcome'"
    }

    # 8. -Builds lists, in both forms `powershell -File` and `&` deliver.
    $one = @(ConvertTo-BenchBuildList @('a=C:\x\alc.exe,b=D:\y,z\alc.exe'))
    Check 'a comma-separated -Builds string is split at each name=' ($one.Count -eq 2 -and $one[1] -eq 'b=D:\y,z\alc.exe') ($one -join ' | ')
    $two = @(ConvertTo-BenchBuildList @('a=C:\x\alc.exe', 'b=C:\y\alc.exe'))
    Check 'a -Builds array is kept as it is' ($two.Count -eq 2 -and $two[0] -eq 'a=C:\x\alc.exe') ($two -join ' | ')

    # 7. The APPDATA/LOCALAPPDATA sandbox.
    $sandbox = New-BenchSandbox -Dir (Join-Path $Scratch 'sandbox')
    Check 'APPDATA is sandboxed' (Test-BenchPathUnder $sandbox['APPDATA'] $Scratch) "APPDATA=$($sandbox['APPDATA'])"
    Check 'LOCALAPPDATA is sandboxed' (Test-BenchPathUnder $sandbox['LOCALAPPDATA'] $Scratch) "LOCALAPPDATA=$($sandbox['LOCALAPPDATA'])"
    $saved = Set-BenchEnvironment $sandbox
    try {
        $problems = @(Get-BenchSafetyProblems)
        Check 'the sandbox passes the safety check' ($problems.Count -eq 0) ($problems -join '; ')
        $realLocal = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
        [Environment]::SetEnvironmentVariable('LOCALAPPDATA', $realLocal)
        $problems = @(Get-BenchSafetyProblems)
        Check 'the real LOCALAPPDATA is flagged' (@($problems | Where-Object { $_ -like 'LOCALAPPDATA=*real*' }).Count -ge 1) ($problems -join '; ')
        [Environment]::SetEnvironmentVariable('APPDATA', $null)
        $problems = @(Get-BenchSafetyProblems)
        Check 'an unset APPDATA is flagged' (@($problems | Where-Object { $_ -like 'APPDATA is not set*' }).Count -eq 1) ($problems -join '; ')
    } finally {
        Restore-BenchEnvironment $saved
    }
}
finally {
    # Whatever is still running of what this test started, stopped through
    # the objects it holds; then every one checked gone by PID and start time.
    foreach ($process in $mine) {
        if (-not $process.HasExited) {
            $outcome = Stop-BenchProcess -Record (New-BenchProcessRecord -Process $process)
            Write-Host "clean-up: pid $($process.Id) $outcome"
        }
    }
    $left = @()
    foreach ($process in $mine) {
        $start = $process.StartTime.ToUniversalTime().Ticks
        $now = Get-Process -Id $process.Id -ErrorAction SilentlyContinue
        if ($now) {
            try { if ([Math]::Abs($now.StartTime.ToUniversalTime().Ticks - $start) -lt 10) { $left += $process.Id } } catch { }
        }
    }
    Check 'nothing this test started is left running (by PID and start time)' ($left.Count -eq 0) "left: $($left -join ',')"
    Write-Host ("started: " + (($mine | ForEach-Object { "$($_.Id)@$($_.StartTime.ToString('HH:mm:ss.fff'))" }) -join ', '))
}

if ($failures.Count) {
    Write-Host "FAILED: $($failures.Count) check(s)"
    exit 1
}
Write-Host 'PASS'
exit 0
