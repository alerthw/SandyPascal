<#
.SYNOPSIS
Builds the mesh patch from its source: bin\d3d12.dll (C++) and bin\meshemu\tools\meshemu-conv.exe (Rust).
.DESCRIPTION
Needs Visual Studio's C++ tools, the Windows SDK and Rust. The package takes the ready-built files in bin\, so this is
only for a change to the source.
.PARAMETER Tests
Also builds the test program (tests\harness.cpp) into the work folder.
#>
param([switch]$Tests)
$ErrorActionPreference = 'Stop'

$source = $PSScriptRoot
$work = Join-Path (Resolve-Path "$source\..\..").Path 'target\mesh-patch'
New-Item -ItemType Directory -Force "$work\proxy", "$work\tests" | Out-Null

$kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
$dxc = Get-ChildItem "$kits\*\x64\dxc.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
if (-not $dxc) { throw 'dxc.exe is missing: install the Windows SDK.' }
$installer = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer"
$vs = & "$installer\vswhere.exe" -latest -products * -property installationPath `
    -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64
if (-not $vs) { throw "Visual Studio's C++ tools are missing." }
$env:PATH = "$installer;$env:PATH"

# Runs a command line in $folder with the C++ tools on the path.
function Invoke-Cpp([string]$Folder, [string]$Line) {
    $file = Join-Path $Folder 'build.cmd'
    [IO.File]::WriteAllText($file, "@echo off`r`ncall `"$vs\VC\Auxiliary\Build\vcvars64.bat`" >nul`r`ncd /d `"%~dp0`"`r`n$Line`r`n")
    $output = & cmd /c "`"$file`"" 2>&1 | ForEach-Object { "$_" }
    if ($LASTEXITCODE) { $output | Where-Object { $_ -match 'error|fatal' }; throw "The C++ build failed in $Folder." }
}

# A compiled shader as a C array.
function ConvertTo-Header([string]$Binary, [string]$Header, [string]$Name) {
    $bytes = ([IO.File]::ReadAllBytes($Binary) | ForEach-Object { '0x{0:x2}' -f $_ }) -join ','
    [IO.File]::WriteAllText($Header, "#pragma once`nstatic const unsigned char $Name[] = {$bytes};`n")
}

Write-Host 'd3d12.dll...'
Copy-Item "$source\proxy\*" "$work\proxy" -Force
& $dxc -nologo -T vs_6_0 -E main "$work\proxy\nullvs.hlsl" -Fo "$work\proxy\nullvs.dxil"
if ($LASTEXITCODE) { throw 'dxc failed.' }
ConvertTo-Header "$work\proxy\nullvs.dxil" "$work\proxy\nullvs.h" 'kNullVs'
# No /arch here: both engines load this file, and /arch:AVX2 stops it on CPUs without AVX2 (0xC000001D).
$line = 'ml64 /nologo /c /Fo exports.obj exports.asm && ml64 /nologo /c /Fo genhooks.obj genhooks.asm && ' +
    'cl /nologo /LD /O2 /Oi /GL /Gy /Gw /DNDEBUG /Zi /EHsc /std:c++17 /W3 /D_CRT_SECURE_NO_WARNINGS ' +
    "/d1trimfile:`"$work\proxy\\`" proxy.cpp exports.obj genhooks.obj /Fe:d3d12.dll " +
    '/link /DEF:d3d12.def /DEBUG /PDBALTPATH:%%_PDB%% /OPT:REF /OPT:ICF /LTCG'
Invoke-Cpp "$work\proxy" $line
Copy-Item "$work\proxy\d3d12.dll" "$source\bin\d3d12.dll" -Force

Write-Host 'meshemu-conv.exe...'
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
$before = $env:RUSTFLAGS, $env:CARGO_TARGET_DIR
Push-Location "$source\conv"
try {
    # RUSTFLAGS replaces the flags of conv\.cargo\config.toml, so the static C runtime is named again.
    $env:RUSTFLAGS = "--remap-path-prefix=$cargo=/cargo --remap-path-prefix=$source=/src --remap-path-prefix=$work=/target " +
        '-C target-feature=+crt-static -C link-arg=/PDBALTPATH:%_PDB%'
    $env:CARGO_TARGET_DIR = "$work\conv"
    & cargo build --release
    if ($LASTEXITCODE) { throw 'cargo failed.' }
} finally {
    Pop-Location
    $env:RUSTFLAGS, $env:CARGO_TARGET_DIR = $before
}
Copy-Item "$work\conv\release\meshemu-conv.exe" "$source\bin\meshemu\tools\meshemu-conv.exe" -Force

if ($Tests) {
    Write-Host 'the test program...'
    Copy-Item "$source\tests\*" "$work\tests" -Force
    foreach ($s in @('ms_6_6', 'ms_simple', 'kMs'), @('ms_6_6', 'ms_game', 'kMsGame'), @('ps_6_6', 'ps_simple', 'kPs'), @('ps_6_6', 'ps_wide', 'kPsWide')) {
        & $dxc -nologo -T $s[0] -E main "$work\tests\$($s[1]).hlsl" -Fo "$work\tests\$($s[1]).dxil"
        if ($LASTEXITCODE) { throw "dxc failed for $($s[1])." }
        ConvertTo-Header "$work\tests\$($s[1]).dxil" "$work\tests\$($s[1]).h" $s[2]
    }
    Invoke-Cpp "$work\tests" 'cl /nologo /O2 /EHsc /std:c++17 /D_CRT_SECURE_NO_WARNINGS harness.cpp /Fe:harness.exe d3d12.lib dxgi.lib'
}
Get-FileHash "$source\bin\d3d12.dll", "$source\bin\meshemu\tools\meshemu-conv.exe" -Algorithm SHA256 |
    ForEach-Object { '{0}  {1}' -f $_.Hash.Substring(0, 12), $_.Path }
