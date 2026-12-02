# Offline tests. Load only the installer helpers, never the release download or
# persistent PATH writes. Real fixture executables (a fake pairmux.exe and a
# fake uv.exe that records its argv) exercise discovery and exit codes.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Assert-True {
    param([bool]$Condition, [string]$Message)
    if (-not $Condition) { throw $Message }
}

$installer = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.ps1'
$tokens = $null
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($installer, [ref]$tokens, [ref]$errors)
Assert-True ($errors.Count -eq 0) 'Installer does not parse.'
foreach ($name in @('Test-PathContains', 'Get-AlcPairmuxVersionReady', 'Get-AlcPairmuxStatus', 'Update-AlcSessionPath', 'Write-AlcPairmuxManual', 'Install-AlcPairmux')) {
    $definition = $ast.Find({ param($node)
        $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
    }, $true)
    Assert-True ($null -ne $definition) "Installer is missing the pairmux dependency helper $name."
    . ([scriptblock]::Create($definition.Extent.Text))
}
$realUpdatePath = ${function:Update-AlcSessionPath}
# Supply registry-like values without modifying the real User/Machine PATH.
function Update-AlcSessionPath {
    & $script:realUpdatePath -UserPath $script:userPath -MachinePath $script:machinePath
}

$environmentNames = @('Path', 'ALC_NO_PAIRMUX_INSTALL', 'ALC_NO_TMUX_INSTALL', 'ALC_NO_PATH_UPDATE', 'ALC_PAIRMUX_FIXTURE')
$originalEnvironment = @{}
foreach ($name in $environmentNames) {
    $originalEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
$tempDir = Join-Path ([IO.Path]::GetTempPath()) ('alc-pairmux-test-' + [guid]::NewGuid().ToString('N'))
$passed = 0
try {
    # Version parsing needs no fixture executables.
    foreach ($version in @('1.10.0', '1.10.1', '1.11.0', '2.0.0', '10.0.0', 'pairmux 1.10.0', 'v1.10.2', '1.10.0+build.5', '1.10.1-rc.1', "1.10.0`r`n")) {
        Assert-True (Get-AlcPairmuxVersionReady $version) "Compatible version was refused: $version"
    }
    foreach ($version in @('1.9.0', '1.9.9', '1.8.9', '1.10.0-rc.1', '1.10.0-alpha', '0.99.99', '1.10', 'pairmux unknown', '', '1.10.0.1', '1.10.0rc1', '4294967296.0.0')) {
        Assert-True (-not (Get-AlcPairmuxVersionReady $version)) "Old or unparseable version was accepted: $version"
    }
    $passed++
    Write-Host 'PASS: version-parsing'

    New-Item -ItemType Directory -Path $tempDir | Out-Null
    $fixtureExe = Join-Path $tempDir 'fixture.exe'
    # Framework csc emits an executable runnable from both Windows PowerShell
    # and PowerShell 7 (Add-Type in PS7 cannot emit ConsoleApplication).
    $compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe'
    $fixtureSource = Join-Path $tempDir 'fixture.cs'
    [IO.File]::WriteAllText($fixtureSource, @'
using System;
using System.IO;
class InstallerFixture {
    static int Main(string[] args) {
        string root = Environment.GetEnvironmentVariable("ALC_PAIRMUX_FIXTURE");
        string exe = System.Diagnostics.Process.GetCurrentProcess().MainModule.FileName;
        string dir = Path.GetDirectoryName(exe);
        if (Path.GetFileName(exe).Equals("pairmux.exe", StringComparison.OrdinalIgnoreCase)) {
            File.AppendAllText(Path.Combine(root, "probes"), dir + Environment.NewLine);
            if (args.Length != 1 || args[0] != "version") return 90;
            // Probes supply EOF on stdin and use stdout, not stderr.
            if (!Console.IsInputRedirected) return 91;
            if (Console.ReadLine() != null) return 92;
            Console.Error.WriteLine("diagnostic (not version output)");
            Console.Write(File.ReadAllText(Path.Combine(dir, "version")));
            return Int32.Parse(File.ReadAllText(Path.Combine(dir, "exit")));
        }
        // uv.exe: record argv, then optionally put a pairmux.exe in place.
        File.AppendAllText(Path.Combine(root, "calls"), String.Join(" ", args) + Environment.NewLine);
        if (File.Exists(Path.Combine(root, "uv-stderr"))) Console.Error.WriteLine("uv diagnostic");
        string destination = File.ReadAllText(Path.Combine(root, "destination"));
        if (destination.Length > 0) {
            Directory.CreateDirectory(destination);
            File.Copy(Path.Combine(root, "source.exe"), Path.Combine(destination, "pairmux.exe"), true);
            File.Copy(Path.Combine(root, "after-version"), Path.Combine(destination, "version"), true);
            File.WriteAllText(Path.Combine(destination, "exit"), "0");
        }
        return Int32.Parse(File.ReadAllText(Path.Combine(root, "uv-exit")));
    }
}
'@)
    & $compiler /nologo /target:exe "/out:$fixtureExe" $fixtureSource
    Assert-True ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $fixtureExe)) 'Fixture compilation failed.'

    function New-Case {
        param([string]$Name)
        $script:caseName = $Name
        $script:fixture = Join-Path $tempDir $Name
        New-Item -ItemType Directory -Path $script:fixture | Out-Null
        $env:ALC_PAIRMUX_FIXTURE = $script:fixture
        $env:ALC_NO_PAIRMUX_INSTALL = $null
        $env:ALC_NO_TMUX_INSTALL = $null
        $env:ALC_NO_PATH_UPDATE = $null
        $env:Path = $script:fixture
        $script:userPath = ''
        $script:machinePath = ''
        $global:LASTEXITCODE = 0
        foreach ($file in @('calls', 'probes', 'destination')) {
            [IO.File]::WriteAllText((Join-Path $script:fixture $file), '')
        }
        [IO.File]::WriteAllText((Join-Path $script:fixture 'uv-exit'), '0')
        [IO.File]::WriteAllText((Join-Path $script:fixture 'after-version'), '1.10.0')
        Copy-Item -LiteralPath $fixtureExe -Destination (Join-Path $script:fixture 'source.exe')
    }
    function Add-Pairmux {
        param([string]$Directory, [string]$Version, [int]$ExitCode = 0)
        $dir = Join-Path $script:fixture $Directory
        New-Item -ItemType Directory -Path $dir | Out-Null
        Copy-Item -LiteralPath $fixtureExe -Destination (Join-Path $dir 'pairmux.exe')
        [IO.File]::WriteAllText((Join-Path $dir 'version'), $Version)
        [IO.File]::WriteAllText((Join-Path $dir 'exit'), [string]$ExitCode)
        $env:Path += ";$dir"
        return $dir
    }
    function Add-Uv {
        param([string]$Destination = '', [int]$ExitCode = 0)
        Copy-Item -LiteralPath $fixtureExe -Destination (Join-Path $script:fixture 'uv.exe')
        [IO.File]::WriteAllText((Join-Path $script:fixture 'destination'), $Destination)
        [IO.File]::WriteAllText((Join-Path $script:fixture 'uv-exit'), [string]$ExitCode)
    }
    function Assert-Calls {
        param([string]$Expected)
        $actual = [IO.File]::ReadAllText((Join-Path $script:fixture 'calls')).Trim()
        Assert-True ($actual -eq $Expected) "$script:caseName expected calls [$Expected], got [$actual]"
    }
    function Test-Install {
        $script:output = Install-AlcPairmux *>&1 | Out-String
    }
    function Pass {
        $script:passed++
        Write-Host "PASS: $script:caseName"
    }
    $installArgs = 'tool install --upgrade pairmux'
    $ready = 'pairmux.*ready.*--mux'
    $manual = 'uv tool install pairmux'

    # A missing dependency phase or wrong uv arguments fail these assertions
    # about real discovery and the installer's uv invocation.
    New-Case 'missing-with-uv'
    $destination = Join-Path $fixture 'installed'
    Add-Uv -Destination $destination
    $userPath = $destination
    Test-Install
    Assert-Calls $installArgs
    Assert-True (Get-AlcPairmuxStatus).Ready "Installed pairmux was not discovered. $output"
    Assert-True ($output -match $ready) "No verified success message. $output"
    Pass

    foreach ($version in @('1.10.0', '1.11.0', '2.0.0', 'pairmux 1.10.1')) {
        New-Case "compatible-$version"
        $null = Add-Pairmux 'existing' $version
        Add-Uv
        Test-Install
        Assert-Calls ''
        Assert-True ($output -match $ready) "Compatible version was refused: $version. $output"
        Pass
    }

    foreach ($version in @('1.9.0', '1.9.9', '1.10.0-rc.1', 'pairmux unknown')) {
        New-Case "upgrade-$version"
        $old = Add-Pairmux 'existing' $version
        Add-Uv -Destination $old
        Test-Install
        Assert-Calls $installArgs
        Assert-True ($output -match $ready) "Existing old pairmux was not upgraded: $version. $output"
        Pass
    }

    New-Case 'failed-version-command'
    $old = Add-Pairmux 'existing' '1.10.0' 7
    Add-Uv -Destination $old
    Test-Install
    Assert-Calls $installArgs
    Assert-True ($output -match $ready) "A failing version probe was not repaired. $output"
    Pass

    New-Case 'functions-and-aliases-are-not-pairmux'
    function pairmux { '9.9.9' }
    try {
        Assert-True (-not (Get-AlcPairmuxStatus).Ready) 'A shell function was accepted as pairmux.'
        Set-Alias -Name pairmux -Value Write-Output
        try {
            Assert-True (-not (Get-AlcPairmuxStatus).Ready) 'A shell alias was accepted as pairmux.'
        } finally { Remove-Item Alias:pairmux }
    } finally { Remove-Item Function:pairmux }
    Pass

    New-Case 'old-path-still-shadows-installed-pairmux'
    $null = Add-Pairmux 'old' '1.9.0'
    $destination = Join-Path $fixture 'installed'
    Add-Uv -Destination $destination
    $userPath = $destination
    Test-Install
    Assert-Calls $installArgs
    Assert-True (-not (Get-AlcPairmuxStatus).Ready) 'Later installation was reported usable despite an older PATH entry.'
    Assert-True ($output -match 'PATH' -and $output -notmatch $ready) "Missing shadowing warning: $output"
    Pass

    New-Case 'opt-out'
    $env:ALC_NO_PAIRMUX_INSTALL = '1'
    Add-Uv
    Test-Install
    Assert-Calls ''
    Assert-True ($output -match 'ALC_NO_PAIRMUX_INSTALL=1') "Missing opt-out message. $output"
    Pass

    New-Case 'opt-out-tmux-alias'
    $env:ALC_NO_TMUX_INSTALL = '1'
    Add-Uv
    Test-Install
    Assert-Calls ''
    Assert-True ($output -match 'ALC_NO_TMUX_INSTALL=1') "Missing alias opt-out message. $output"
    Pass

    New-Case 'no-uv'
    Test-Install
    Assert-Calls ''
    Assert-True ($output -match 'uv is not installed' -and $output -match $manual) "Missing manual fallback. $output"
    Assert-True ($output -match 'https://docs\.astral\.sh/uv/' -and $output -match 'https://pairmux\.treeleaves30760\.com') "Missing manual links. $output"
    Assert-True ($output -match 'alc --share --mux' -and $output -match 'sharing works without it') "Missing scope note. $output"
    Assert-True ($output -notmatch $ready) "Unverified success. $output"
    Assert-True ($global:LASTEXITCODE -eq 0) 'Missing uv leaked into the caller exit status.'
    Pass

    New-Case 'failed-uv-exit-code'
    Add-Uv -ExitCode 42
    Test-Install
    Assert-Calls $installArgs
    Assert-True ($output -match '42') "External exit code was lost. $output"
    Assert-True ($output -notmatch $ready) "A failed install was reported successful. $output"
    Assert-True ($output -match $manual) "Missing recovery command. $output"
    Assert-True ($global:LASTEXITCODE -eq 0) 'Optional uv failure leaked into the caller exit status.'
    Pass

    New-Case 'nonzero-uv-but-usable-after-reprobe'
    $destination = Join-Path $fixture 'installed'
    Add-Uv -Destination $destination -ExitCode 42
    $userPath = $destination
    Test-Install
    Assert-True ($output -match '42') "uv failure was hidden. $output"
    Assert-True ($output -match $ready) "Usability should be based on re-probing. $output"
    Pass

    New-Case 'zero-uv-but-still-missing'
    Add-Uv
    Test-Install
    Assert-Calls $installArgs
    Assert-True ($output -notmatch $ready) "Unverified success. $output"
    Assert-True ($output -match $manual) "Missing recovery command. $output"
    Pass

    New-Case 'still-prerelease-after-install'
    $destination = Join-Path $fixture 'installed'
    Add-Uv -Destination $destination
    [IO.File]::WriteAllText((Join-Path $fixture 'after-version'), '1.10.0-rc.2')
    $userPath = $destination
    Test-Install
    Assert-Calls $installArgs
    Assert-True ($output -notmatch $ready) "A pre-release was reported ready. $output"
    Pass

    New-Case 'path-merge-preserves-session-and-deduplicates'
    $session = Join-Path $fixture 'session-only'
    $user = Join-Path $fixture 'user'
    $machine = Join-Path $fixture 'machine'
    $env:Path = "$session;$user"
    $userPath = "$($user.ToUpperInvariant())\;;$machine"
    $machinePath = "$session;$machine"
    Update-AlcSessionPath
    Assert-True ($env:Path -eq "$session;$user;$machine") "PATH was replaced or duplicated: $env:Path"
    Pass

    New-Case 'path-root-entry-preserved'
    $userPath = 'C:\'
    Update-AlcSessionPath
    Assert-True ($env:Path -eq "$fixture;C:\") "An absolute drive root became drive-relative: $env:Path"
    Pass

    New-Case 'path-opt-out'
    $env:ALC_NO_PATH_UPDATE = '1'
    $before = $env:Path
    $destination = Join-Path $fixture 'installed'
    Add-Uv -Destination $destination
    $userPath = $destination
    Test-Install
    Assert-Calls $installArgs
    Assert-True ($env:Path -eq $before) 'ALC_NO_PATH_UPDATE did not prevent session PATH refresh.'
    Assert-True ($output -match '(new terminal|[Rr]estart)' -and $output -notmatch $ready) "Missing restart guidance. $output"
    Update-AlcSessionPath
    Assert-True ($env:Path -eq $before) 'Direct PATH merge ignored opt-out.'
    Pass

    New-Case 'uv-stderr-does-not-hide-exit-code'
    Add-Uv -ExitCode 42
    [IO.File]::WriteAllText((Join-Path $fixture 'uv-stderr'), '')
    Test-Install
    Assert-True ($output -match '42') "Native stderr hid the uv exit code. $output"
    Pass

    New-Case 'uv-spawn-failure'
    Add-Uv
    [IO.File]::WriteAllText((Join-Path $fixture 'uv.exe'), 'not an executable')
    Test-Install
    Assert-True ($output -match 'Could not run uv' -and $output -match $manual) "Missing spawn-failure guidance. $output"
    Assert-True ($output -notmatch $ready) "Spawn failure was reported successful. $output"
    Pass

    New-Case 'path-refresh-failure-is-optional'
    $normalUpdatePath = ${function:Update-AlcSessionPath}
    function Update-AlcSessionPath { throw 'PATH refresh denied' }
    try {
        Add-Uv
        Test-Install
        Assert-True ($output -match 'PATH refresh denied' -and $output -match $manual) "Missing refresh-failure guidance. $output"
    } finally { Set-Item Function:Update-AlcSessionPath $normalUpdatePath }
    Pass

    New-Case 'native-error-preference-does-not-lose-uv-exit'
    $PSNativeCommandUseErrorActionPreference = $true
    Add-Uv -ExitCode 42
    Test-Install
    Assert-True ($output -match '42') "Native error preference hid the uv exit code. $output"
    Pass

    Write-Host "Windows pairmux offline tests passed on PowerShell $($PSVersionTable.PSVersion): $passed"
} finally {
    foreach ($name in $environmentNames) {
        [Environment]::SetEnvironmentVariable($name, $originalEnvironment[$name], 'Process')
    }
    Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
}
