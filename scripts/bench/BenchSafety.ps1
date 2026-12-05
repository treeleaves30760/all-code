<#
Dot-sourced by the benchmark scripts. Makes sure a benchmark can never start
a real agent CLI or read the owner's real agent homes:

  New-BenchSandbox <dir>   compiles StubAgent.cs once into <dir>\stubs and copies
                           it under every agent's name and pairmux's; creates an
                           empty throwaway home <dir>\home (.claude, .codex inside)
                           and throwaway APPDATA / LOCALAPPDATA under <dir>\appdata
                           (alc's default config dir and its usage cache live
                           there); returns the environment that points alc at them.
  Get-BenchSafetyProblems  checks the current process environment (what a child
                           inherits) and returns every reason it is not safe:
                           an ALC_*_BIN or ALC_PAIRMUX unset, relative, missing,
                           or resolving to the program PATH would find (the real
                           tool, or its mise shim); a home that is the real
                           profile; an APPDATA or LOCALAPPDATA that is unset or
                           the real one. Empty when safe.

The agent list is every name `binary_for` in src/doctor.rs maps to an
`ALC_*_BIN` override; `alc doctor`, `alc models` (codex debug models) and the
launch paths start nothing else, apart from pairmux (ALC_PAIRMUX).
Windows PowerShell 5.1 compatible.
#>

$script:AlcAgentOverrides = [ordered]@{
    ALC_CLAUDE_BIN   = 'claude'
    ALC_CODEX_BIN    = 'codex'
    ALC_OPENCODE_BIN = 'opencode'
    ALC_PI_BIN       = 'pi'
    ALC_COPILOT_BIN  = 'copilot'
    ALC_GOOSE_BIN    = 'goose'
    ALC_QWEN_BIN     = 'qwen'
    ALC_KIMI_BIN     = 'kimi'
    ALC_AGY_BIN      = 'agy'
    ALC_PAIRMUX      = 'pairmux'
}

function New-BenchSandbox {
    param([Parameter(Mandatory = $true)][string] $Dir, [string] $HomeDir)
    $stubs = Join-Path $Dir 'stubs'
    New-Item -ItemType Directory -Force -Path $stubs | Out-Null
    $source = Join-Path $PSScriptRoot 'StubAgent.cs'
    $built = Join-Path $stubs 'stub-agent.exe'
    $stale = (-not (Test-Path $built)) -or ((Get-Item $built).LastWriteTimeUtc -lt (Get-Item $source).LastWriteTimeUtc)
    if ($stale) {
        Remove-Item -Force $built -ErrorAction SilentlyContinue
        Add-Type -TypeDefinition (Get-Content -Raw -LiteralPath $source) -OutputAssembly $built -OutputType ConsoleApplication
    }
    # A given home is used as it is (never written to here); the default one is made empty.
    if (-not $HomeDir) {
        $HomeDir = Join-Path $Dir 'home'
        foreach ($sub in '.claude', '.codex') { New-Item -ItemType Directory -Force -Path (Join-Path $HomeDir $sub) | Out-Null }
    }
    $envs = [ordered]@{}
    foreach ($name in $script:AlcAgentOverrides.Keys) {
        $exe = Join-Path $stubs ($script:AlcAgentOverrides[$name] + '.exe')
        if ($stale -or -not (Test-Path $exe)) { Copy-Item -Force $built $exe }
        $envs[$name] = $exe
    }
    # alc's default config dir (%APPDATA%\alc) and its local cache
    # (%LOCALAPPDATA%\alc\cache, where `usage` and `tps` write the parse cache
    # and the kept statistics): never the real ones, also when no
    # --config-dir is passed. Beside the home, not inside it: a given home is
    # never written to.
    $appData = Join-Path $Dir 'appdata\Roaming'
    $localAppData = Join-Path $Dir 'appdata\Local'
    New-Item -ItemType Directory -Force -Path $appData, $localAppData | Out-Null
    $envs['APPDATA'] = $appData
    $envs['LOCALAPPDATA'] = $localAppData
    $envs['USERPROFILE'] = $HomeDir
    $envs['HOME'] = $HomeDir
    $envs['CLAUDE_CONFIG_DIR'] = Join-Path $HomeDir '.claude'
    $envs['CODEX_HOME'] = Join-Path $HomeDir '.codex'
    $envs['ALC_LITELLM_URL'] = 'off'
    $envs['ALC_AGY_NO_KEYRING'] = '1'
    $envs['ALC_AGY_CREDENTIAL_FILE'] = Join-Path $HomeDir 'agy-login'
    # Where the stubs log their calls (they write beside themselves; this only names it).
    $envs['ALC_BENCH_STUB_LOG'] = Join-Path $stubs 'stub-calls.log'
    foreach ($name in 'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'OPENAI_API_KEY', 'OPENAI_BASE_URL') {
        $envs[$name] = ''
    }
    return $envs
}

# The real profile, taken from the Windows shell folder API rather than from
# USERPROFILE (which a sandbox overrides).
function Get-RealProfile {
    return [Environment]::GetFolderPath([Environment+SpecialFolder]::UserProfile)
}

function Get-BenchSafetyProblems {
    param([string[]] $Skip = @())
    $problems = @()
    $real = (Get-RealProfile).TrimEnd('\')
    foreach ($name in $script:AlcAgentOverrides.Keys) {
        if ($Skip -contains $name) { continue }
        $value = [Environment]::GetEnvironmentVariable($name)
        $program = $script:AlcAgentOverrides[$name]
        if (-not $value) { $problems += "$name is not set: alc would run the real ``$program`` from PATH"; continue }
        if (-not [System.IO.Path]::IsPathRooted($value)) { $problems += "$name=$value is not an absolute path: alc would search PATH"; continue }
        if (-not (Test-Path -LiteralPath $value -PathType Leaf)) { $problems += "$name=$value does not exist"; continue }
        $full = [System.IO.Path]::GetFullPath($value)
        if ($full -match '\\mise\\(shims|installs)\\') { $problems += "$name=$value is a mise shim or install, not a stub"; continue }
        # What PATH would find: a stub is never that file.
        foreach ($found in @(Get-Command -All -CommandType Application -Name $program -ErrorAction SilentlyContinue)) {
            if ($found.Path -and ([System.IO.Path]::GetFullPath($found.Path) -ieq $full)) {
                $problems += "$name=$value is the ``$program`` PATH resolves to, not a stub"
            }
        }
    }
    foreach ($name in 'USERPROFILE', 'HOME', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME') {
        $value = [Environment]::GetEnvironmentVariable($name)
        if (-not $value) { $problems += "$name is not set: alc would fall back to the real home"; continue }
        $full = [System.IO.Path]::GetFullPath($value).TrimEnd('\')
        if ($full -ieq $real) { $problems += "$name=$value is the real profile" }
        foreach ($sub in '.claude', '.codex') {
            if ($full -ieq (Join-Path $real $sub)) { $problems += "$name=$value is the real $sub" }
        }
    }
    $realFolders = @{
        APPDATA      = [Environment]::GetFolderPath([Environment+SpecialFolder]::ApplicationData)
        LOCALAPPDATA = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    }
    foreach ($name in 'APPDATA', 'LOCALAPPDATA') {
        $value = [Environment]::GetEnvironmentVariable($name)
        if (-not $value) { $problems += "$name is not set: alc would fall back to the real profile's"; continue }
        $full = [System.IO.Path]::GetFullPath($value).TrimEnd('\')
        foreach ($realName in $realFolders.Keys) {
            $realDir = $realFolders[$realName].TrimEnd('\')
            if ($realDir -and $full -ieq $realDir) { $problems += "$name=$value is the real %$realName%" }
        }
        if ($full -ieq $real -or $full -ieq (Join-Path $real 'AppData\Roaming') -or $full -ieq (Join-Path $real 'AppData\Local')) {
            $problems += "$name=$value is in the real profile"
        }
    }
    return $problems
}

# A `-Builds name=<alc.exe>,...` list, however it arrived. Called as a script
# (`& script.ps1 -Builds a=x,b=y`) PowerShell hands over an array; started with
# `powershell -File script.ps1 -Builds "a=x,b=y"` it hands over ONE string,
# which used to be taken as a single build named `a` at the path `x,b=y`
# ("cannot find the file"). Each element is split at every comma that starts
# a new `name=` pair, so a comma inside a path is left alone.
function ConvertTo-BenchBuildList([string[]] $Builds) {
    $list = @()
    foreach ($element in @($Builds)) {
        foreach ($part in ($element -split ',(?=\s*[^,=\\/:]+=)')) {
            $part = $part.Trim()
            if (-not $part) { continue }
            if ($part -notmatch '^[^=]+=.+') { throw "-Builds wants name=<alc.exe> pairs; got '$part'" }
            $list += $part
        }
    }
    return $list
}

# Sets a dictionary of variables in this process (children inherit them) and
# returns what was there before, for Restore-BenchEnvironment.
function Set-BenchEnvironment($vars) {
    $saved = @{}
    foreach ($k in $vars.Keys) {
        $saved[$k] = [Environment]::GetEnvironmentVariable($k)
        if ($vars[$k] -eq '') { [Environment]::SetEnvironmentVariable($k, $null) }
        else { [Environment]::SetEnvironmentVariable($k, [string]$vars[$k]) }
    }
    return $saved
}

function Restore-BenchEnvironment($saved) {
    foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
}

# ---------------------------------------------------------------------------
# Stopping only what this run started.
#
# THE RULE: a process is stopped only through proof that it is the process
# this run started. A bare PID is never proof: Windows hands a PID out again
# within minutes, and a benchmark once force-stopped a stranger that way. The
# proof is one of:
#   - a process object this run holds from the spawn (Start-Process -PassThru,
#     [Diagnostics.Process]::Start): while its handle is open the PID cannot be
#     reused, so it can only name that process;
#   - a PID learned second-hand (a hub.json, a process listing), adopted only
#     if the process started at or after this run did and - where the run has
#     a directory of its own the program runs from - its executable is under
#     that directory; and its start time re-read immediately before the stop.
# Every stop goes through Stop-BenchProcess, which re-reads the start time and
# the path just before it kills, and kills through the handle it holds.
#
#   New-BenchProcessRecord -Process <p> [-Root <dir>] [-NotBefore <time>]
#                          a record for a process this run started itself
#   Find-BenchProcess -Id <pid> -NotBefore <time> [-Root <dir>] [-StartTicks <t>]
#                          adopts a PID learned second-hand; .Refused says why not
#   Find-BenchProcessesUnder -Root <dir> -NotBefore <time>
#                          every process whose executable is under <dir>, adopted
#   Stop-BenchProcess -Record <r>
#                          'exited' | 'stopped' | 'refused: <why>' | 'kill failed: <why>'
#   Test-BenchProcessAlive -Record <r>
#                          whether that very process is still running
#
# Start times are compared as UTC ticks, within 1 microsecond: Win32_Process
# reports CreationDate to the microsecond, Process.StartTime to 100 ns.
# ---------------------------------------------------------------------------

function Get-BenchProcessPath([Diagnostics.Process] $Process) {
    $path = $null
    try { $path = $Process.MainModule.FileName } catch { $path = $null }
    if (-not $path) { try { $path = $Process.Path } catch { $path = $null } }
    if ($path) { $path = $path.Replace('\\?\', '') }
    return $path
}

function Test-BenchPathUnder([string] $Path, [string] $Dir) {
    if (-not $Path -or -not $Dir) { return $false }
    $full = [System.IO.Path]::GetFullPath($Path)
    $prefix = [System.IO.Path]::GetFullPath($Dir).TrimEnd('\') + '\'
    return $full.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}

function New-BenchRecord($Process, [long] $StartTicks, [string] $Root, [string] $Label, [string] $Refused) {
    $id = 0
    if ($Process) { $id = $Process.Id }
    return [pscustomobject]@{
        Id         = $id
        StartTicks = $StartTicks
        Root       = $Root
        Label      = $Label
        Process    = $Process
        Refused    = $Refused
    }
}

function New-BenchProcessRecord {
    param(
        [Parameter(Mandatory = $true)] [Diagnostics.Process] $Process,
        [string] $Root,
        [Nullable[DateTime]] $NotBefore,
        [string] $Label
    )
    # Holding the handle from here on is what keeps the PID this process's.
    try {
        $null = $Process.Handle
        $start = $Process.StartTime.ToUniversalTime().Ticks
    } catch {
        return New-BenchRecord $null 0 $Root $Label "cannot open process $($Process.Id): $($_.Exception.Message)"
    }
    if ($null -ne $NotBefore -and $start -lt ([DateTime]$NotBefore).ToUniversalTime().Ticks) {
        return New-BenchRecord $null 0 $Root $Label "process $($Process.Id) started before this run"
    }
    return New-BenchRecord $Process $start $Root $Label $null
}

function Find-BenchProcess {
    param(
        [Parameter(Mandatory = $true)] [int] $Id,
        [Parameter(Mandatory = $true)] [DateTime] $NotBefore,
        [string] $Root,
        [Nullable[long]] $StartTicks,
        [string] $Label
    )
    $process = Get-Process -Id $Id -ErrorAction SilentlyContinue
    if (-not $process) { return New-BenchRecord $null 0 $Root $Label "pid $Id is not running" }
    try {
        $null = $process.Handle
        $start = $process.StartTime.ToUniversalTime().Ticks
    } catch {
        return New-BenchRecord $null 0 $Root $Label "pid $Id cannot be opened: $($_.Exception.Message)"
    }
    if ($start -lt $NotBefore.ToUniversalTime().Ticks) {
        return New-BenchRecord $null 0 $Root $Label "pid $Id started at $([DateTime]::new($start, 'Utc').ToString('o')), before this run: not one of its processes"
    }
    if ($null -ne $StartTicks -and [Math]::Abs($start - [long]$StartTicks) -ge 10) {
        return New-BenchRecord $null 0 $Root $Label "pid $Id is not the process that was listed (start time differs)"
    }
    if ($Root) {
        $path = Get-BenchProcessPath $process
        if (-not (Test-BenchPathUnder $path $Root)) {
            return New-BenchRecord $null 0 $Root $Label "pid $Id runs $path, which is not under $Root"
        }
    }
    return New-BenchRecord $process $start $Root $Label $null
}

function Find-BenchProcessesUnder {
    param(
        [Parameter(Mandatory = $true)] [string] $Root,
        [Parameter(Mandatory = $true)] [DateTime] $NotBefore
    )
    $records = @()
    foreach ($listed in @(Get-CimInstance Win32_Process)) {
        $path = $listed.ExecutablePath
        if (-not $path) { continue }
        if (-not (Test-BenchPathUnder $path.Replace('\\?\', '') $Root)) { continue }
        if ($listed.ProcessId -eq $PID) { continue }
        $ticks = $null
        if ($listed.CreationDate) { $ticks = $listed.CreationDate.ToUniversalTime().Ticks }
        # The listing took a while: adopted only if the PID still names the
        # process listed, and it runs from under the root.
        $records += Find-BenchProcess -Id ([int]$listed.ProcessId) -NotBefore $NotBefore -Root $Root -StartTicks $ticks -Label $listed.Name
    }
    return $records
}

function Test-BenchProcessAlive($Record) {
    if (-not $Record -or -not $Record.Process) { return $false }
    try { return -not $Record.Process.HasExited } catch { return $false }
}

function Stop-BenchProcess {
    param([Parameter(Mandatory = $true)] $Record, [int] $WaitMs = 10000)
    if ($Record.Refused) { return "refused: $($Record.Refused)" }
    $held = $Record.Process
    if (-not $held) { return 'refused: no process held for this record' }
    try { if ($held.HasExited) { return 'exited' } } catch { return "refused: cannot tell whether pid $($Record.Id) is running" }
    # Immediately before the stop: the PID, looked up afresh, must still be
    # the process recorded - same start time, and under the root if one was
    # given. The held handle already pins the PID; this also catches a record
    # made with the wrong start time.
    $now = Get-Process -Id $Record.Id -ErrorAction SilentlyContinue
    if (-not $now) { return 'exited' }
    try {
        $null = $now.Handle
        $nowStart = $now.StartTime.ToUniversalTime().Ticks
        $heldStart = $held.StartTime.ToUniversalTime().Ticks
    } catch {
        return "refused: pid $($Record.Id) cannot be opened: $($_.Exception.Message)"
    }
    if ([Math]::Abs($nowStart - $Record.StartTicks) -ge 10 -or [Math]::Abs($heldStart - $Record.StartTicks) -ge 10) {
        return "refused: pid $($Record.Id) started at $([DateTime]::new($nowStart, 'Utc').ToString('o')), not at the recorded $([DateTime]::new($Record.StartTicks, 'Utc').ToString('o'))"
    }
    if ($Record.Root) {
        $path = Get-BenchProcessPath $now
        if (-not (Test-BenchPathUnder $path $Record.Root)) {
            return "refused: pid $($Record.Id) runs $path, which is not under $($Record.Root)"
        }
    }
    try {
        $held.Kill()
    } catch {
        try { if ($held.HasExited) { return 'exited' } } catch { }
        return "kill failed: $($_.Exception.Message)"
    }
    if (-not $held.WaitForExit($WaitMs)) { return "kill failed: pid $($Record.Id) still running after $WaitMs ms" }
    return 'stopped'
}
