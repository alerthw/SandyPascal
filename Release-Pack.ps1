<#
.SYNOPSIS
  Clean, verified SandyPascal portable release packager & GitHub uploader.
.DESCRIPTION
  Assembles a clean portable ZIP from freshly built launcher/runtime/telemetry
  artifacts, enforces strict file & SHA-256 assertions (never silently dropping
  ViceHook.dll, SandyTelemetry.asi, meshemu, or shader-replace), generates
  FILES.sha256 and SHA256SUMS.txt, and optionally uploads to GitHub Release
  via streaming Windows Schannel curl.exe --http1.1 with starter-asset cleanup.
#>
param(
    [string]$Version = "2.0.0",
    [string]$Tag = "v$Version",
    [string]$Dependencies = "",
    [string]$ViceHookDll = "",
    [string]$FixNvScript = "",
    [string]$OutDir = "",
    [string]$ReleaseTitle = "",
    [string]$NotesFile = "",
    [string]$Repo = "alerthw/SandyPascal",
    [switch]$Upload
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

$root = $PSScriptRoot
$parent = Split-Path -Parent $root
if ([string]::IsNullOrWhiteSpace($Dependencies)) {
    $Dependencies = if ($env:SP_DEPENDENCIES_DIR) { $env:SP_DEPENDENCIES_DIR } else { Join-Path $parent '.vodka-sandypascal\dist\v2.0.0-sandypascal' }
}
if ([string]::IsNullOrWhiteSpace($ViceHookDll)) {
    $ViceHookDll = if ($env:SP_VICEHOOK_DLL) { $env:SP_VICEHOOK_DLL } else { Join-Path $parent 'SandyPascal-Studio\runtime\mods\ViceHook.dll' }
}
if ([string]::IsNullOrWhiteSpace($FixNvScript)) {
    $FixNvScript = if ($env:SP_FIXNV_SCRIPT) { $env:SP_FIXNV_SCRIPT } else { Join-Path $parent 'SandyPascal-Studio\Fix-Nvidia-Shader-Heap-Admin.cmd' }
}
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = if ($env:SP_OUT_DIR) { $env:SP_OUT_DIR } else { $parent }
}
$expectedViceHookSha = '4BFB5C67614BFE3FEC5E1B5DA1C352CFD3C5C7EDED48DD2E4204508F92C68402'

$vodkaExe = Join-Path $root 'runtime\target\release\vodka.exe'
$launcherExe = Join-Path $root 'launcher\target\release\SandyPascal-Launcher.exe'
$rpcExe = Join-Path $root 'launcher\target\release\sandypascal-rpc.exe'
$probeExe = Join-Path $root 'package\sp-probe.exe'
$telemetryAsi = Join-Path $root 'package\bridge\SandyTelemetry.asi'

foreach ($req in @($vodkaExe, $launcherExe, $rpcExe, $probeExe, $telemetryAsi, $ViceHookDll, $FixNvScript)) {
    if (-not (Test-Path -LiteralPath $req)) {
        throw "Missing required build artifact: $req"
    }
}

$vhHash = (Get-FileHash -LiteralPath $ViceHookDll -Algorithm SHA256).Hash
if ($vhHash -ne $expectedViceHookSha) {
    throw "ViceHook.dll SHA-256 mismatch! Got $vhHash, expected $expectedViceHookSha"
}

$proto = (& $vodkaExe sp-protocol).Trim()
$spver = (& $vodkaExe sp-version).Trim()
if ($proto -ne 'sp-runtime-1') { throw "Invalid runtime sp-protocol: $proto" }
if ($spver -notin @($Version, '1.0.8')) { throw "Runtime sp-version mismatch: got $spver, expected $Version (or 1.0.8 protocol)" }

$shaderLines = Get-Content -LiteralPath (Join-Path $root 'launcher\app\shaders.sha256')
foreach ($line in $shaderLines) {
    $hash, $name = $line -split '  ', 2
    $sp = Join-Path $Dependencies "shader-replace\$name"
    if (-not (Test-Path -LiteralPath $sp)) { throw "Missing shader-replace/$name" }
    $actual = (Get-FileHash -LiteralPath $sp -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $hash.ToLowerInvariant()) { throw "Shader hash mismatch for $name" }
}

$buildKey = [guid]::NewGuid().ToString('N')
$stage = Join-Path $root "package\release-stage-$buildKey"
$defTmp = Join-Path $root "package\release-defaults-$buildKey"
New-Item -ItemType Directory -Force -Path `
    (Join-Path $stage 'runtime\mods'), `
    (Join-Path $stage 'runtime\meshemu'), `
    (Join-Path $stage 'telemetry'), `
    $defTmp | Out-Null

# Top-level launcher, helper tools & docs
Copy-Item -LiteralPath $launcherExe -Destination (Join-Path $stage 'SandyPascal.exe') -Force
Copy-Item -LiteralPath $rpcExe -Destination (Join-Path $stage 'sp-presence.exe') -Force
Copy-Item -LiteralPath $probeExe -Destination (Join-Path $stage 'sp-probe.exe') -Force
Copy-Item -LiteralPath $FixNvScript -Destination (Join-Path $stage 'Fix-Nvidia-Shader-Heap-Admin.cmd') -Force
Copy-Item -LiteralPath (Join-Path $root 'runtime\LICENSE') -Destination (Join-Path $stage 'LICENSE') -Force
Copy-Item -LiteralPath (Join-Path $root 'README.md') -Destination (Join-Path $stage 'README.md') -Force
Copy-Item -LiteralPath (Join-Path $root 'README.ru.md') -Destination (Join-Path $stage 'README.ru.md') -Force
Copy-Item -LiteralPath (Join-Path $root 'ATTRIBUTION.md') -Destination (Join-Path $stage 'ATTRIBUTION.md') -Force
Copy-Item -LiteralPath (Join-Path $root 'CHANGELOG.md') -Destination (Join-Path $stage 'CHANGELOG.md') -Force

# Core runtime dependencies
foreach ($item in @('D3D12', 'SDL3.dll', 'shader-replace', 'fsr', 'cs-names.tsv', 'sdl3-license.txt', 'd3d12.dll', 'ambient-live.txt')) {
    $src = Join-Path $Dependencies $item
    if (-not (Test-Path -LiteralPath $src)) { throw "Missing runtime dependency: $src" }
    Copy-Item -LiteralPath $src -Destination (Join-Path $stage 'runtime') -Recurse -Force
}
Copy-Item -LiteralPath (Join-Path $root 'launcher\stock-controls.txt') -Destination (Join-Path $stage 'runtime\bindings.ini') -Force
Copy-Item -LiteralPath $vodkaExe -Destination (Join-Path $stage 'runtime\vodka.exe') -Force

# Clean meshemu whitelist (NEVER copy cache/, dump/, or *.log)
$meshemuDst = Join-Path $stage 'runtime\meshemu'
foreach ($mf in @('tools', 'batch.txt', 'corner.txt', 'fast-nn.txt', 'skip.txt', 'skip-nn.txt.off', 'skip-shadows.txt.off', 'skip-slow.txt.off', 'wave-reads-all.txt', 'LICENSE', 'README.md', 'CHANGELOG.md', 'THIRD_PARTY_NOTICES.md')) {
    $mp = Join-Path $Dependencies "meshemu\$mf"
    if (Test-Path -LiteralPath $mp) {
        Copy-Item -LiteralPath $mp -Destination $meshemuDst -Recurse -Force
    }
}

# Telemetry bridge (ViceHook + SandyTelemetry.asi + licenses)
Copy-Item -LiteralPath $ViceHookDll -Destination (Join-Path $stage 'runtime\mods\ViceHook.dll') -Force
Copy-Item -LiteralPath $telemetryAsi -Destination (Join-Path $stage 'runtime\mods\SandyTelemetry.asi') -Force
foreach ($tf in @('LICENSE', 'LICENSE-nativedb', 'LICENSE-ViceHook', 'NOTICE.md')) {
    $tp = Join-Path $root "telemetry\$tf"
    if (-not (Test-Path -LiteralPath $tp)) { throw "Missing telemetry license: $tp" }
    Copy-Item -LiteralPath $tp -Destination (Join-Path $stage 'telemetry') -Force
}

# Generate fresh runtime/settings.default.ini
Push-Location $defTmp
try {
    & (Join-Path $stage 'runtime\vodka.exe') sp-defaults | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "vodka.exe sp-defaults failed ($LASTEXITCODE)" }
    Copy-Item -LiteralPath (Join-Path $defTmp 'settings.default.ini') -Destination (Join-Path $stage 'runtime\settings.default.ini') -Force
} finally {
    Pop-Location
}

# Strict integrity & cleanliness assertions
$mustExist = @(
    'SandyPascal.exe',
    'sp-presence.exe',
    'sp-probe.exe',
    'Fix-Nvidia-Shader-Heap-Admin.cmd',
    'README.md',
    'README.ru.md',
    'ATTRIBUTION.md',
    'CHANGELOG.md',
    'runtime\vodka.exe',
    'runtime\d3d12.dll',
    'runtime\D3D12\D3D12Core.dll',
    'runtime\SDL3.dll',
    'runtime\bindings.ini',
    'runtime\settings.default.ini',
    'runtime\mods\ViceHook.dll',
    'runtime\mods\SandyTelemetry.asi',
    'runtime\meshemu\tools\meshemu-conv.exe',
    'runtime\meshemu\tools\dxcompiler.dll',
    'runtime\meshemu\corner.txt',
    'runtime\meshemu\batch.txt',
    'runtime\meshemu\skip.txt',
    'runtime\meshemu\wave-reads-all.txt',
    'runtime\ambient-live.txt',
    'telemetry\NOTICE.md'
)
foreach ($rel in $mustExist) {
    if (-not (Test-Path -LiteralPath (Join-Path $stage $rel))) {
        throw "ASSERTION FAILED: Missing required release file: $rel"
    }
}
$forbidden = Get-ChildItem -LiteralPath $stage -Recurse -File | Where-Object {
    $_.Extension -eq '.log' -or $_.Name -eq 'settings.ini' -or $_.FullName -match '\\meshemu\\(cache|dump)\\'
}
if ($forbidden) {
    throw "ASSERTION FAILED: Forbidden files in release stage: $($forbidden.FullName -join ', ')"
}

# Generate FILES.sha256
$filesShaPath = Join-Path $stage 'FILES.sha256'
$allFiles = Get-ChildItem -LiteralPath $stage -Recurse -File | Sort-Object FullName
$shaLines = foreach ($f in $allFiles) {
    $rel = $f.FullName.Substring($stage.Length + 1).Replace('\', '/')
    $hash = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $rel"
}
[IO.File]::WriteAllLines($filesShaPath, $shaLines, [Text.UTF8Encoding]::new($false))
Copy-Item -LiteralPath $filesShaPath -Destination (Join-Path $OutDir 'FILES.sha256') -Force

# Pack clean ZIP
$zipName = "SandyPascal-v$Version-win64.zip"
$zipPath = Join-Path $OutDir $zipName
$tmpZip = Join-Path $root "package\$zipName.tmp"
if (Test-Path -LiteralPath $tmpZip) { Remove-Item -LiteralPath $tmpZip -Force }
[IO.Compression.ZipFile]::CreateFromDirectory($stage, $tmpZip, [IO.Compression.CompressionLevel]::Optimal, $false)
Move-Item -LiteralPath $tmpZip -Destination $zipPath -Force

$zipItem = Get-Item -LiteralPath $zipPath
$zipSha = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
$vodkaSha = (Get-FileHash -LiteralPath (Join-Path $stage 'runtime\vodka.exe') -Algorithm SHA256).Hash.ToLowerInvariant()
$launcherSha = (Get-FileHash -LiteralPath (Join-Path $stage 'SandyPascal.exe') -Algorithm SHA256).Hash.ToLowerInvariant()

$sumsPath = Join-Path $OutDir 'SHA256SUMS.txt'
[IO.File]::WriteAllLines($sumsPath, @("$zipSha  $zipName"), [Text.UTF8Encoding]::new($false))

Write-Host "Packed $zipPath ($($shaLines.Count) files + FILES.sha256, $([Math]::Round($zipItem.Length / 1MB, 2)) MB)"
Write-Host "ZIP SHA256:      $zipSha"
Write-Host "vodka.exe SHA256:$vodkaSha"
Write-Host "Launcher SHA256: $launcherSha"

$packageRoot = [IO.Path]::GetFullPath((Join-Path $root 'package'))
foreach ($tmp in @($stage,$defTmp)) {
    if ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($tmp)) -ne $packageRoot -or !$tmp.EndsWith($buildKey)) { throw "Unexpected staging directory $tmp" }
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction Stop
}

if ($Upload) {
    if ($ReleaseTitle -and $NotesFile) {
        gh release edit $Tag --repo $Repo --title $ReleaseTitle --notes-file $NotesFile
        if ($LASTEXITCODE -ne 0) { throw "gh release edit failed: $LASTEXITCODE" }
    } elseif ($NotesFile) {
        gh release edit $Tag --repo $Repo --notes-file $NotesFile
        if ($LASTEXITCODE -ne 0) { throw "gh release edit failed: $LASTEXITCODE" }
    }

    gh release upload $Tag (Join-Path $OutDir 'FILES.sha256') $sumsPath --repo $Repo --clobber
    if ($LASTEXITCODE -ne 0) { throw "Failed uploading checksums: $LASTEXITCODE" }

    $token = (gh auth token).Trim()
    $respFile = Join-Path $root 'package\upload-resp.json'
    $curlBin = 'C:\Program Files\Git\mingw64\bin\curl.exe'
    if (-not (Test-Path -LiteralPath $curlBin)) { $curlBin = 'curl.exe' }
    $rates = @('1500k', '1000k', '800k', '600k', '1200k')
    $uploaded = $false
    for ($attempt = 1; $attempt -le 5; $attempt++) {
        $rel = gh api "repos/$Repo/releases/tags/$Tag" | ConvertFrom-Json
        foreach ($a in ($rel.assets | Where-Object { $_.name -eq $zipName })) {
            Write-Host "Deleting prior asset id=$($a.id) state=$($a.state) size=$($a.size)"
            gh api -X DELETE "repos/$Repo/releases/assets/$($a.id)" | Out-Null
        }
        $rate = $rates[$attempt - 1]
        $uploadUrl = "https://uploads.github.com/repos/$Repo/releases/$($rel.id)/assets?name=$zipName"
        Write-Host "Uploading $zipName (attempt $attempt/5, rate=$rate via $curlBin)..."
        $res = & $curlBin --http1.1 --tlsv1.2 --no-buffer --limit-rate $rate -sS -o $respFile -w "%{http_code} bytes=%{size_upload} time=%{time_total}" `
            -X POST `
            -H "Authorization: Bearer $token" `
            -H "Accept: application/vnd.github+json" `
            -H "Content-Type: application/zip" `
            -H "Expect:" `
            -T $zipPath `
            $uploadUrl
        Write-Host "Attempt $attempt result: exit=$LASTEXITCODE $res"
        if ($LASTEXITCODE -eq 0 -and $res -like '201*') {
            $uploaded = $true
            break
        }
        Start-Sleep -Seconds 3
    }
    Remove-Item -LiteralPath $respFile -Force -ErrorAction Ignore
    if (-not $uploaded) { throw "Failed to upload $zipName after 5 attempts!" }
    gh api "repos/$Repo/releases/tags/$Tag" --jq '{tag: .tag_name, name: .name, assets: [.assets[] | {name: .name, state: .state, size: .size}]}'
}
