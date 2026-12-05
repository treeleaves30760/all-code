<#
.SYNOPSIS
Type-checks and lints alc for Linux from a Windows machine.

.DESCRIPTION
Runs, for the Linux target (default x86_64-unknown-linux-gnu):

    cargo check  --target <t> --all-targets --all-features
    cargo clippy --target <t> --all-targets --all-features -- -D warnings

This is a TYPE-CHECK ONLY. Nothing is linked and nothing is run: it catches
code that does not compile on unix (a `#[cfg(unix)]` branch nobody built,
a type that differs per platform) and clippy findings there, and it says
nothing about whether the program or its tests work on Linux.

Why stand-ins are needed: `ring`'s build script compiles C for the target,
and `cargo check` still runs build scripts. With no Linux C compiler on
PATH it fails. Unless a real cross compiler (`x86_64-linux-gnu-gcc` for the
default target) is on PATH, this script writes a stand-in compiler and
archiver - two small `.cmd` files that only create the output file they are
asked for - into a folder of its own under the target directory, and points
`CC_<target>` / `AR_<target>` at them. The empty objects they produce are
never linked, because nothing is.

Uses its own target directory (default `target\unix-check`) so it never
invalidates the normal Windows build.

Exits non-zero if either command fails, or if `cargo check` reports any
warning in this crate.

.PARAMETER Target
The Rust target triple. Must already be installed (`rustup target add`);
this script does not install anything.

.PARAMETER TargetDir
The cargo target directory to use. Default: `target\unix-check` under the
repository root.
#>
param(
    [string]$Target = 'x86_64-unknown-linux-gnu',
    [string]$TargetDir
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$root = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) {
    $TargetDir = Join-Path $root 'target\unix-check'
}
$TargetDir = [IO.Path]::GetFullPath($TargetDir)

Write-Host "check-unix: TYPE-CHECK ONLY for $Target - nothing is linked or run."

$installed = & rustup target list --installed 2>$null
if ($LASTEXITCODE -ne 0 -or -not ($installed -contains $Target)) {
    Write-Host "check-unix: the Rust target $Target is not installed. Install it with:"
    Write-Host "    rustup target add $Target"
    exit 2
}

$envKey = $Target -replace '-', '_'
$saved = @{}
foreach ($name in @("CC_$envKey", "AR_$envKey", 'CARGO_TARGET_DIR')) {
    $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}

# The GNU cross toolchain prefix cc-rs looks for, e.g. x86_64-linux-gnu-gcc.
$parts = $Target.Split('-')
$gnuPrefix = if ($parts.Length -ge 4) { "$($parts[0])-$($parts[2])-$($parts[3])" } else { $Target }
$realCc = Get-Command "$gnuPrefix-gcc" -ErrorAction SilentlyContinue
$realAr = Get-Command "$gnuPrefix-ar" -ErrorAction SilentlyContinue

$script:code = 1
try {
    New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
    $env:CARGO_TARGET_DIR = $TargetDir

    if ($realCc -and $realAr) {
        Write-Host "check-unix: using the cross compiler on PATH: $($realCc.Source)"
        Remove-Item "Env:CC_$envKey" -ErrorAction SilentlyContinue
        Remove-Item "Env:AR_$envKey" -ErrorAction SilentlyContinue
    } else {
        $standIns = Join-Path $TargetDir 'stand-ins'
        New-Item -ItemType Directory -Force -Path $standIns | Out-Null
        $cc = Join-Path $standIns 'cc.cmd'
        $ar = Join-Path $standIns 'ar.cmd'
        # A compiler that compiles nothing: it creates the file named by
        # `-o` (empty) and succeeds. Prints nothing, so cc-rs's compiler
        # family detection falls back to gcc with a warning - expected.
        $ccText = @(
            '@echo off',
            'setlocal',
            ':next',
            'if "%~1"=="" exit /b 0',
            'if "%~1"=="-o" (',
            '  type nul > "%~2"',
            '  exit /b 0',
            ')',
            'shift',
            'goto next'
        ) -join "`r`n"
        # An archiver that archives nothing: it creates the archive named
        # after the mode (`ar cq lib.a ...`) if it is not there yet; an index
        # request (`ar s lib.a`) finds it already made.
        $arText = @(
            '@echo off',
            'if "%~2"=="" exit /b 0',
            'if not exist "%~2" type nul > "%~2"',
            'exit /b 0'
        ) -join "`r`n"
        [IO.File]::WriteAllText($cc, $ccText + "`r`n", [Text.Encoding]::ASCII)
        [IO.File]::WriteAllText($ar, $arText + "`r`n", [Text.Encoding]::ASCII)
        Set-Item "Env:CC_$envKey" $cc
        Set-Item "Env:AR_$envKey" $ar
        Write-Host "check-unix: no $gnuPrefix-gcc on PATH; using stand-in C compiler and archiver in $standIns"
        Write-Host "check-unix: (C code in dependencies is not compiled; Rust code is fully type-checked)"
    }

    Push-Location $root
    try {
        $failed = @()

        Write-Host ''
        Write-Host "check-unix: cargo check --target $Target --all-targets --all-features"
        $checkOutput = & cmd /d /c "cargo check --target $Target --all-targets --all-features --message-format short 2>&1"
        $checkExit = $LASTEXITCODE
        $checkOutput | Where-Object { $_ -notmatch '^\s+(Compiling|Checking) ' } | ForEach-Object { Write-Host $_ }
        # Short-format diagnostics in this crate: `path:line:col: warning: ...`.
        $ourWarnings = @($checkOutput | Where-Object { $_ -match '^[^\s].*:\d+:\d+: warning' })
        if ($checkExit -ne 0) { $failed += "cargo check exited $checkExit" }
        if ($ourWarnings.Count -gt 0) { $failed += "cargo check reported $($ourWarnings.Count) warning(s)" }

        Write-Host ''
        Write-Host "check-unix: cargo clippy --target $Target --all-targets --all-features -- -D warnings"
        $clippyOutput = & cmd /d /c "cargo clippy --target $Target --all-targets --all-features --message-format short -- -D warnings 2>&1"
        $clippyExit = $LASTEXITCODE
        $clippyOutput | Where-Object { $_ -notmatch '^\s+(Compiling|Checking) ' } | ForEach-Object { Write-Host $_ }
        if ($clippyExit -ne 0) { $failed += "cargo clippy exited $clippyExit" }

        Write-Host ''
        if ($failed.Count -gt 0) {
            Write-Host "check-unix: FAILED for $Target (type-check only): $($failed -join '; ')"
            $script:code = 1
        } else {
            Write-Host "check-unix: clean for $Target (type-check and clippy only; nothing was linked or run)"
            $script:code = 0
        }
    } finally {
        Pop-Location
    }
} finally {
    foreach ($name in $saved.Keys) {
        if ($null -eq $saved[$name]) {
            Remove-Item "Env:$name" -ErrorAction SilentlyContinue
        } else {
            Set-Item "Env:$name" $saved[$name]
        }
    }
}
exit $script:code
