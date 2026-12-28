param([Parameter(Mandatory)][string]$ViceHook)
$ErrorActionPreference='Stop'
$dir=New-Item -ItemType Directory -Force "$PSScriptRoot/package/fixture"
& "$PSScriptRoot/Build-Telemetry.ps1" -ViceHook $ViceHook -Dest $dir.FullName
$vc=& "$([Environment]::GetFolderPath('ProgramFilesX86'))\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Auxiliary\Build\vcvars64.bat'|Select-Object -First 1
$sdk=(Resolve-Path "$ViceHook/SDK").Path
Push-Location $dir.FullName
try {
 Copy-Item runtime/mods/SandyTelemetry.asi .
 cmd.exe /d /c "call `"$vc`" >nul && cl /nologo /LD /MT /EHsc /std:c++17 /I `"$sdk\inc`" ../../telemetry/tests/mock.cpp /Fe:ViceHook.dll && cl /nologo /MT ../../telemetry/tests/host.cpp"
 if($LASTEXITCODE){throw 'Fixture build failed'}
  foreach($hero in 'Джейсон','Лусия'){
     Remove-Item Env:SP_TELEMETRY_FLOW -ErrorAction SilentlyContinue
     $path=if($hero -eq 'Джейсон'){./host.exe}else{./host.exe second}
     if($LASTEXITCODE -or $path -notmatch '^scene-\d+\.json$'){throw 'Host failed (default)'}
     $s=[IO.File]::ReadAllText((Resolve-Path $path),[Text.Encoding]::UTF8)|ConvertFrom-Json
     $s|ConvertTo-Json -Compress
     if($s.character -ne $hero -or $s.location -notlike '*Washington Beach*' -or $null -ne $s.story_done -or $null -ne $s.mission){throw 'Telemetry default mismatch (flow must stay disabled)'}
     $env:SP_TELEMETRY_FLOW='1'
     $path=if($hero -eq 'Джейсон'){./host.exe}else{./host.exe second}
     if($LASTEXITCODE -or $path -notmatch '^scene-\d+\.json$'){throw 'Host failed (flow=1)'}
     $s=[IO.File]::ReadAllText((Resolve-Path $path),[Text.Encoding]::UTF8)|ConvertFrom-Json
     $s|ConvertTo-Json -Compress
     if($s.character -ne $hero -or $s.location -notlike '*Washington Beach*' -or $s.story_done -ne 1 -or ($hero -eq 'Джейсон' -and $s.mission -ne 'Gone Fishing') -or ($hero -eq 'Лусия' -and $s.mission)){throw 'Telemetry flow=1 mismatch'}
  }
  Remove-Item Env:SP_TELEMETRY_FLOW -ErrorAction SilentlyContinue
}finally{Pop-Location}
