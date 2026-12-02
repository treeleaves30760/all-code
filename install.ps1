$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repo = 'treeleaves30760/all-code'
$installDir = if ($env:ALC_INSTALL_DIR) { $env:ALC_INSTALL_DIR } else { Join-Path $HOME '.local\bin' }
$version = if ($env:ALC_VERSION) { $env:ALC_VERSION } else { 'latest' }

function Invoke-Download {
    param([Parameter(Mandatory = $true)][string]$Uri, [Parameter(Mandatory = $true)][string]$OutFile)
    $curl = Get-Command curl.exe -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $curl) {
        $curl = Get-Command curl -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
    }
    if ($curl) {
        & $curl.Source -fsSL --retry 3 --retry-delay 1 $Uri -o $OutFile
        if ($LASTEXITCODE -eq 0) { return }
        Remove-Item -Force -LiteralPath $OutFile -ErrorAction SilentlyContinue
    }
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $OutFile
            return
        } catch {
            Remove-Item -Force -LiteralPath $OutFile -ErrorAction SilentlyContinue
            if ($attempt -eq 3) { throw }
            Start-Sleep -Seconds $attempt
        }
    }
}

function Test-PathContains {
    param(
        [AllowNull()][string]$PathValue,
        [Parameter(Mandatory = $true)][string]$Directory
    )
    foreach ($entry in @($PathValue -split ';' | Where-Object { $_ })) {
        try {
            $expandedEntry = [Environment]::ExpandEnvironmentVariables($entry)
            if ([IO.Path]::GetFullPath($expandedEntry).TrimEnd('\') -ieq $Directory) {
                return $true
            }
        } catch {
            continue
        }
    }
    return $false
}

function Get-AlcWindowsArchitecture {
    # PROCESSOR_ARCHITEW6432 reports the operating-system architecture when a
    # 32-bit PowerShell process is running on 64-bit Windows. It must take
    # precedence over PROCESSOR_ARCHITECTURE, which only describes the process.
    $architecture = $env:PROCESSOR_ARCHITEW6432
    if ([string]::IsNullOrWhiteSpace($architecture)) {
        $architecture = $env:PROCESSOR_ARCHITECTURE
    }
    if ([string]::IsNullOrWhiteSpace($architecture)) {
        throw 'Could not detect the Windows CPU architecture from PROCESSOR_ARCHITEW6432 or PROCESSOR_ARCHITECTURE.'
    }

    switch ($architecture.Trim().ToUpperInvariant()) {
        'AMD64' { return 'x86_64' }
        'X64' { return 'x86_64' }
        'X86_64' { return 'x86_64' }
        'ARM64' { return 'aarch64' }
        'AARCH64' { return 'aarch64' }
        default {
            throw "Unsupported Windows CPU architecture: $architecture. alc supports x64 and ARM64 Windows."
        }
    }
}

function Get-AlcPairmuxVersionReady {
    # Mirrors alc's runtime check: major.minor.patch from the first word that
    # starts with a digit; a pre-release (1.10.0-rc.1) is older than its release.
    param([AllowNull()][string]$Text)
    foreach ($word in @(([string]$Text) -split '\s+')) {
        $word = $word.TrimStart('v')
        if ($word -notmatch '^[0-9]') { continue }
        $match = [regex]::Match($word, '^([0-9]+)\.([0-9]+)\.([0-9]+)(?:$|([-+])(.*)$)')
        [uint32]$major = 0
        [uint32]$minor = 0
        [uint32]$patch = 0
        if (-not $match.Success -or
            -not [uint32]::TryParse($match.Groups[1].Value, [ref]$major) -or
            -not [uint32]::TryParse($match.Groups[2].Value, [ref]$minor) -or
            -not [uint32]::TryParse($match.Groups[3].Value, [ref]$patch)) {
            return $false
        }
        if ($major -ne 1) { return ($major -gt 1) }
        if ($minor -ne 10) { return ($minor -gt 10) }
        if ($patch -ne 0) { return $true }
        $preRelease = $match.Groups[4].Value -eq '-' -and $match.Groups[5].Value.Length -gt 0
        return (-not $preRelease)
    }
    return $false
}

function Get-AlcPairmuxStatus {
    # Only a real executable counts; shell aliases and functions do not.
    $candidate = Get-Command -Name pairmux -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $candidate) {
        return [pscustomobject]@{ Ready = $false; Reason = 'pairmux is not on PATH' }
    }
    $process = New-Object System.Diagnostics.Process
    try {
        $process.StartInfo.FileName = $candidate.Source
        $process.StartInfo.Arguments = 'version'
        $process.StartInfo.UseShellExecute = $false
        $process.StartInfo.CreateNoWindow = $true
        $process.StartInfo.RedirectStandardInput = $true
        $process.StartInfo.RedirectStandardOutput = $true
        $process.StartInfo.RedirectStandardError = $true
        # Windows PowerShell writes the console input encoding's byte-order
        # mark into a redirected stdin the moment the process starts. Start it
        # under an encoding with no preamble and put the console's back.
        $savedInputEncoding = $null
        try {
            if ([Console]::InputEncoding.GetPreamble().Length -gt 0) {
                $savedInputEncoding = [Console]::InputEncoding
                [Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
            }
        } catch { $savedInputEncoding = $null }
        try {
            $null = $process.Start()
        } finally {
            if ($null -ne $savedInputEncoding) {
                try { [Console]::InputEncoding = $savedInputEncoding } catch { }
            }
        }
        $process.StandardInput.Close()
        # Drain stderr concurrently so a diagnostic cannot fill the pipe.
        $stderr = $process.StandardError.ReadToEndAsync()
        $text = $process.StandardOutput.ReadToEnd()
        $process.WaitForExit()
        $null = $stderr.GetAwaiter().GetResult()
        $exitCode = $process.ExitCode
    } catch {
        return [pscustomobject]@{ Ready = $false; Reason = "Could not run $($candidate.Source) version: $($_.Exception.Message)" }
    } finally {
        $process.Dispose()
    }
    if ($exitCode -ne 0) {
        return [pscustomobject]@{ Ready = $false; Reason = "pairmux version failed for the first pairmux on PATH ($($candidate.Source))" }
    }
    if (-not (Get-AlcPairmuxVersionReady $text)) {
        return [pscustomobject]@{ Ready = $false; Reason = "The first pairmux on PATH ($($candidate.Source)) is older than 1.10.0 or its version cannot be parsed" }
    }
    return [pscustomobject]@{ Ready = $true; Reason = '' }
}

function Update-AlcSessionPath {
    param(
        [AllowNull()][string]$UserPath = [Environment]::GetEnvironmentVariable('Path', 'User'),
        [AllowNull()][string]$MachinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    )
    if ($env:ALC_NO_PATH_UPDATE -eq '1') { return }
    # Append new package-manager entries, preserving session-only paths and
    # their order. Never replace the current PATH with registry values.
    foreach ($entry in @(($UserPath + ';' + $MachinePath) -split ';' | Where-Object { $_ })) {
        try {
            $directory = [IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($entry))
        } catch { continue }
        if (-not (Test-PathContains -PathValue $env:Path -Directory $directory.TrimEnd('\'))) {
            if ([string]::IsNullOrEmpty($env:Path)) { $env:Path = $directory }
            else { $env:Path += ";$directory" }
        }
    }
}

function Write-AlcPairmuxManual {
    Write-Host 'alc is installed; only alc --share --mux needs pairmux 1.10.0+ (sharing works without it). Install/upgrade manually:'
    Write-Host '  uv tool install pairmux   (or: uv tool upgrade pairmux; get uv at https://docs.astral.sh/uv/)'
    Write-Host '  or the installer at https://pairmux.treeleaves30760.com'
    Write-Host 'Then restart your terminal and check PATH and pairmux version.'
}

function Install-AlcPairmux {
    if ($env:ALC_NO_PAIRMUX_INSTALL -eq '1') {
        Write-Host 'Skipping pairmux dependency setup (ALC_NO_PAIRMUX_INSTALL=1).'
        return
    }
    # ALC_NO_TMUX_INSTALL is the opt-out from when --mux used tmux; keep honouring it.
    if ($env:ALC_NO_TMUX_INSTALL -eq '1') {
        Write-Host 'Skipping pairmux dependency setup (ALC_NO_TMUX_INSTALL=1).'
        return
    }
    $previousExitCode = Get-Variable -Name LASTEXITCODE -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    try {
        $status = Get-AlcPairmuxStatus
        if ($status.Ready) {
            Write-Host 'pairmux is ready for --mux (1.10.0 or newer).'
            return
        }
        $uv = Get-Command uv -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if (-not $uv) {
            Write-Warning "$($status.Reason); uv is not installed (not installed automatically)."
        } else {
            Write-Host 'Installing or upgrading optional pairmux using uv...'
            # PowerShell 7 can turn nonzero native exits into errors. Record the
            # actual uv result before any PATH refresh or version probe.
            $PSNativeCommandUseErrorActionPreference = $false
            $uvExitCode = $null
            try {
                $savedErrorActionPreference = $ErrorActionPreference
                try {
                    # PS5.1 treats redirected native stderr as an error record.
                    $ErrorActionPreference = 'Continue'
                    & $uv.Source tool install --upgrade pairmux
                    $uvExitCode = $LASTEXITCODE
                } finally {
                    $ErrorActionPreference = $savedErrorActionPreference
                }
                if ($null -eq $uvExitCode) {
                    Write-Warning 'uv did not complete.'
                } elseif ($uvExitCode -ne 0) {
                    Write-Warning "uv exited with code $uvExitCode; pairmux installation/upgrade may have failed."
                }
            } catch {
                Write-Warning "Could not run uv: $($_.Exception.Message)"
            }
            try { Update-AlcSessionPath } catch {
                Write-Warning "Could not refresh session PATH: $($_.Exception.Message)"
            }
            if ($env:ALC_NO_PATH_UPDATE -eq '1') {
                Write-Host 'ALC_NO_PATH_UPDATE=1: session PATH was not refreshed. Restart your terminal to pick up any uv PATH changes.'
            }
            $status = Get-AlcPairmuxStatus
            if ($status.Ready) {
                Write-Host 'pairmux is ready for --mux (1.10.0 or newer).'
                return
            }
            Write-Warning "$($status.Reason) after uv tool install; uv's tool directory (uv tool dir --bin) may not be on PATH yet (run: uv tool update-shell), or an older PATH entry may be hiding it."
        }
    } catch {
        Write-Warning "Optional pairmux setup failed: $($_.Exception.Message)"
    } finally {
        # A best-effort dependency failure must not become the installer exit
        # status in callers (including CI) that forward LASTEXITCODE.
        $global:LASTEXITCODE = $previousExitCode
    }
    Write-AlcPairmuxManual
}

$arch = Get-AlcWindowsArchitecture
$asset = "alc-windows-$arch.zip"
if ($version -eq 'latest') {
    $releaseUrl = "https://github.com/$repo/releases/latest/download"
} else {
    $tag = if ($version.StartsWith('v')) { $version } else { "v$version" }
    $releaseUrl = "https://github.com/$repo/releases/download/$tag"
}

$tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$tempDir = Join-Path $tempRoot ("alc-install-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tempDir | Out-Null

try {
    $archiveDir = Join-Path $tempDir 'archive'
    $checksumDir = Join-Path $tempDir 'checksums'
    New-Item -ItemType Directory -Path $archiveDir, $checksumDir | Out-Null
    $archive = Join-Path $archiveDir $asset
    $checksums = Join-Path $checksumDir 'checksums.txt'
    Write-Host "Downloading $asset..."
    Invoke-Download -Uri "$releaseUrl/$asset" -OutFile $archive
    Invoke-Download -Uri "$releaseUrl/checksums.txt" -OutFile $checksums

    $escapedAsset = [regex]::Escape($asset)
    $checksumLine = Get-Content -LiteralPath $checksums | Where-Object {
        $_ -match "^([0-9a-fA-F]{64})\s+\*?$escapedAsset$"
    } | Select-Object -First 1
    if (-not $checksumLine) {
        throw "No checksum was published for $asset"
    }
    $expected = ([regex]::Match($checksumLine, '^[0-9a-fA-F]{64}')).Value.ToLowerInvariant()
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $archive).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "Checksum mismatch for $asset"
    }

    $extractDir = Join-Path $tempDir 'extract'
    New-Item -ItemType Directory -Path $extractDir | Out-Null
    $alcSource = Join-Path $extractDir 'alc.exe'
    # Read only the root payload; never expand archive-supplied scripts/paths.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $payloads = @($zip.Entries | Where-Object { $_.FullName -ceq 'alc.exe' })
        if ($payloads.Count -ne 1) { throw 'Release archive must contain exactly one root alc.exe payload' }
        $payload = $payloads[0]
        $unixType = ($payload.ExternalAttributes -shr 16) -band 0xF000
        if ($unixType -eq 0xA000 -or $payload.Length -gt 536870912) {
            throw 'Release alc.exe payload is not a regular bounded file'
        }
        $input = $payload.Open()
        $output = [IO.File]::Open($alcSource, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
        try { $input.CopyTo($output); $output.Flush($true) } finally { $output.Dispose(); $input.Dispose() }
    } finally { $zip.Dispose() }
    if (-not (Test-Path -LiteralPath $alcSource -PathType Leaf)) { throw 'Release archive does not contain alc.exe' }

    $runtimeEnvironmentNames = @('ALC_RUNTIME_ORIGIN', 'ALC_RUNTIME_SELECTOR', 'ALC_RUNTIME_SCOPE', 'ALC_RUNTIME_GENERATION', 'ALC_RUNTIME_ID', 'ALC_RUNTIME_INSTALL')
    $runtimeEnvironment = @{}
    foreach ($name in $runtimeEnvironmentNames) {
        $runtimeEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, $null, 'Process')
    }
    try {
        $payloadVersionOutput = (& $alcSource --version 2>&1 | Out-String).Trim()
        if ($LASTEXITCODE -ne 0 -or $payloadVersionOutput -notmatch '^alc ([0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?)$') {
            throw "Downloaded alc failed its version check: $payloadVersionOutput"
        }
        $payloadVersion = $Matches[1]
        if ($version -ne 'latest' -and $payloadVersion -cne $version.TrimStart('v')) {
            throw "Release version $version does not match payload $payloadVersion"
        }
        $installDir = [IO.Path]::GetFullPath($installDir)
        & $alcSource __install --install-to (Join-Path $installDir 'alc.exe') --version $payloadVersion
        if ($LASTEXITCODE -ne 0) {
            throw 'Immutable installation did not complete. Any pending payload and retry instructions were preserved; no process was stopped.'
        }
    } finally {
        foreach ($name in $runtimeEnvironmentNames) {
            [Environment]::SetEnvironmentVariable($name, $runtimeEnvironment[$name], 'Process')
        }
    }

    # The Codex bridge is built into alc from 1.4.0 on. An older install left
    # a separate claude-codex.exe here; removing it keeps a stale copy from
    # answering for anyone who still calls it directly.
    Remove-Item -Force -LiteralPath (Join-Path $installDir 'claude-codex.exe') -ErrorAction SilentlyContinue

    $normalizedInstallDir = [IO.Path]::GetFullPath($installDir).TrimEnd('\')
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $inUserPath = Test-PathContains -PathValue $userPath -Directory $normalizedInstallDir
    $inMachinePath = Test-PathContains -PathValue $machinePath -Directory $normalizedInstallDir
    $inCurrentPath = Test-PathContains -PathValue $env:Path -Directory $normalizedInstallDir
    $pathUpdated = $false
    $pathUpdateError = $null
    if (-not $inUserPath -and -not $inMachinePath -and $env:ALC_NO_PATH_UPDATE -ne '1') {
        try {
            $entries = @($userPath -split ';' | Where-Object { $_ })
            $newUserPath = (@($entries) + $normalizedInstallDir) -join ';'
            [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
            $inUserPath = $true
            $pathUpdated = $true
        } catch {
            $pathUpdateError = $_.Exception.Message
        }
    }
    if (($inUserPath -or $inMachinePath) -and -not $inCurrentPath -and $env:ALC_NO_PATH_UPDATE -ne '1') {
        $env:Path = "$normalizedInstallDir;$env:Path"
        $inCurrentPath = $true
    }

    Write-Host "`nInstalled alc to $(Join-Path $installDir 'alc.exe')"
    if ($pathUpdated) {
        Write-Host 'Added the install directory to your User PATH.'
        Write-Host 'alc is ready in this PowerShell. New terminals will pick it up automatically.'
        Write-Host 'Next: codex login, then: alc --codex claude'
        Write-Host 'Another provider instead: alc config'
    } elseif ($inCurrentPath) {
        Write-Host 'alc is already available on PATH.'
        Write-Host 'Next: codex login, then: alc --codex claude'
        Write-Host 'Another provider instead: alc config'
    } elseif ($inUserPath -or $inMachinePath) {
        Write-Host 'The install directory is already in your persistent PATH.'
        Write-Host 'Restart PowerShell, then: codex login, then: alc --codex claude'
    } else {
        if ($pathUpdateError) {
            Write-Warning "Could not update your User PATH automatically: $pathUpdateError"
        } elseif ($env:ALC_NO_PATH_UPDATE -eq '1') {
            Write-Host 'Automatic PATH updates were disabled by ALC_NO_PATH_UPDATE=1.'
        }
        Write-Host 'alc is installed, but its directory is not on PATH.'
        Write-Host 'Add this directory to Settings > Environment Variables > User variables > Path:'
        Write-Host "  $normalizedInstallDir"
        Write-Host 'Then restart PowerShell, run codex login, and: alc --codex claude'
    }

    Install-AlcPairmux
} finally {
    $resolvedTemp = [IO.Path]::GetFullPath($tempDir)
    if ($resolvedTemp.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -and
        (Split-Path -Leaf $resolvedTemp).StartsWith('alc-install-')) {
        Remove-Item -Recurse -Force -LiteralPath $resolvedTemp -ErrorAction SilentlyContinue
    }
}
