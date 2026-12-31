param([Parameter(Mandatory)][string]$Dependencies,[string]$ViceHook="package/hook",[switch]$DebugBuild,[switch]$FatLto,[switch]$PgoGenerate,[string]$PgoUse="")
$ErrorActionPreference='Stop'
Set-Location -LiteralPath $PSScriptRoot
$source=(Resolve-Path -LiteralPath $Dependencies).Path
$env:CARGO_BUILD_JOBS='1'
$env:CARGO_TARGET_DIR=$null
$flavour=if($DebugBuild){'debug'}else{'release'}
$options=@('--locked','-j','1')
if(!$DebugBuild){$options+='--release'}
$assets='D3D12','SDL3.dll','shader-replace','fsr','bindings.ini','cs-names.tsv','sdl3-license.txt'
foreach($asset in $assets){if(!(Test-Path -LiteralPath (Join-Path $source $asset))){throw "Missing $asset"}}
foreach($line in Get-Content launcher/app/shaders.sha256){
 $hash,$name=$line -split '  ',2
 if((Get-FileHash -LiteralPath (Join-Path $source "shader-replace/$name")).Hash -ne $hash){throw "Shader mismatch: $name"}
}
if(!$env:DXC){
 $env:DXC=Get-ChildItem -Path 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\dxc.exe' | Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
}
if(!$env:DXC){throw 'DXC not found'}
[Diagnostics.Process]::GetCurrentProcess().PriorityClass='Idle';$vc=& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Auxiliary\Build\vcvars64.bat'|Select-Object -First 1
if(!$vc){throw 'Install Visual C++ x64 build tools'}
New-Item -ItemType Directory -Force -Path package |Out-Null
cmd.exe /d /c "call `"$vc`" >nul && cl /nologo /EHsc /MT /std:c++17 /Fo:package\probe.obj launcher\probe.cpp /Fe:package\sp-probe.exe dxgi.lib d3d12.lib advapi32.lib user32.lib"
if($LASTEXITCODE){throw 'Hardware probe build failed'}
foreach($dir in 'launcher','runtime'){
 Push-Location $dir
 try{
 if($dir -eq 'launcher'){
 cargo test --locked -j 1
 if($LASTEXITCODE){throw 'Launcher tests failed'}
 cargo build @options
 }else{
 $env:VODKA_BUILD_ID = 'SandyPascal-2.0.0-Beta3.1-Studio-Universal'
 $flags = @('-C', 'target-cpu=sandybridge', '-C', 'target-feature=-pclmulqdq')
 if($PgoGenerate){$flags += '-C'; $flags += "profile-generate=$PWD/target/pgo-data"}
 elseif($PgoUse){$flags += '-C'; $flags += "profile-use=$PgoUse"; $flags += '-C'; $flags += 'llvm-args=-pgo-warn-missing-function=false'}
 $env:RUSTFLAGS = $flags -join ' '
 if(!$DebugBuild -and !$FatLto){$env:CARGO_PROFILE_RELEASE_LTO='thin';$env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS='8'}
 cargo build @options -p larp --bin vodka
 }
 if($LASTEXITCODE){throw "Build failed in $dir"}
 }finally{Pop-Location}
}
New-Item -ItemType Directory -Force package/runtime,package/assets | Out-Null
foreach($item in $assets){Copy-Item -LiteralPath (Join-Path $source $item) -Destination package/runtime -Recurse -Force}
if(Test-Path -LiteralPath (Join-Path $source 'ambient-live.txt')){Copy-Item -LiteralPath (Join-Path $source 'ambient-live.txt') -Destination package/runtime/ -Force}
if(Test-Path -LiteralPath (Join-Path $source 'd3d12.dll')){Copy-Item -LiteralPath (Join-Path $source 'd3d12.dll') -Destination package/runtime/ -Force}
if(Test-Path -LiteralPath (Join-Path $source 'meshemu')){
 $mDst = 'package/runtime/meshemu'
 New-Item -ItemType Directory -Force $mDst | Out-Null
 foreach($mf in 'tools','batch.txt','corner.txt','fast-nn.txt','skip.txt','skip-nn.txt.off','skip-shadows.txt.off','skip-slow.txt.off','wave-reads-all.txt','LICENSE','README.md','CHANGELOG.md','THIRD_PARTY_NOTICES.md'){
  $mp = Join-Path $source "meshemu/$mf"
  if(Test-Path -LiteralPath $mp){Copy-Item -LiteralPath $mp -Destination $mDst -Recurse -Force}
 }
}
Copy-Item launcher/stock-controls.txt package/runtime/bindings.ini -Force
Copy-Item "launcher/target/$flavour/SandyPascal-Launcher.exe" package/SandyPascal.exe
Copy-Item "launcher/target/$flavour/sandypascal-rpc.exe" package/sp-presence.exe
if(Test-Path launcher/assets/discord-logo-512.png){Copy-Item launcher/assets/discord-logo-512.png package/assets/}
Copy-Item "runtime/target/$flavour/vodka.exe" package/runtime/
Copy-Item runtime/LICENSE,README.md,README.ru.md,ATTRIBUTION.md,CHANGELOG.md package/
# Preserve verified Pascal shader-replace from $Dependencies (do not overwrite with runtime/target/shader-replace)
if((& ./package/runtime/vodka.exe sp-protocol) -ne 'sp-runtime-1'){throw 'Invalid runtime'}
if((& ./package/runtime/vodka.exe sp-version) -ne '1.0.8'){throw 'Runtime version mismatch'}
$staging=New-Item -ItemType Directory -Path (Join-Path $PWD ("package/defaults-"+[Guid]::NewGuid()))
Push-Location $staging.FullName
try{
 & ../runtime/vodka.exe sp-defaults
 if($LASTEXITCODE){throw 'Cannot generate defaults'}
 Copy-Item settings.default.ini ../runtime/
}finally{Pop-Location}
& ./Build-Telemetry.ps1 -ViceHook $ViceHook -Dest package
Write-Host 'Built package/SandyPascal.exe'


