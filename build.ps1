# Tests everything and builds build\Soundra-Setup.exe.
# Needs the .NET 10 SDK, the Visual Studio C++ tools and Inno Setup 6.
param([switch]$EffectOnly)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
New-Item -ItemType Directory -Force build | Out-Null

function Invoke-Checked([scriptblock]$Command) {
    & $Command
    if ($LASTEXITCODE) { throw "Failed: $Command" }
}

# The microphone effect. /MT: no runtime to install; DEPENDENTLOADFLAG: DLLs from System32 only.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$cl = 'cl /nologo /W4 /WX /std:c++20 /EHsc /O2 /MT /guard:cf'
$link = '/link /guard:cf /DEPENDENTLOADFLAG:0x800'
@"
@set PATH=%PATH%;$(Split-Path $vswhere)
@call "$vs\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
$cl /LD /Fobuild\apo.obj /Febuild\soundra_apo.dll src\Effect\apo.cpp $link || exit /b 1
$cl /Fobuild\test.obj /Febuild\effect-test.exe src\Effect\test.cpp $link || exit /b 1
build\effect-test.exe
"@ | Set-Content -Encoding ascii build\effect.cmd
Invoke-Checked { cmd /c build\effect.cmd }
if ($EffectOnly) { return }

Invoke-Checked { dotnet test tests\Soundra.Tests }

# The program with its own copy of .NET, then the installer around it.
if (Test-Path build\app) { Remove-Item -Recurse -Force build\app }
Invoke-Checked { dotnet publish src\Soundra -c Release -o build\app }
$iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is missing: https://jrsoftware.org/isdl.php' }
Invoke-Checked { & $iscc /Q setup\soundra.iss }
Get-FileHash build\Soundra-Setup.exe
