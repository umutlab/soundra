# Builds target\release\soundra.exe. The program embeds the effect, so the effect comes first.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
# Keeps this computer's user name out of the finished files.
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$env:USERPROFILE=~"
$env:CL = "/d1trimfile:`"$env:USERPROFILE`"" # the same for the C code of the Opus decoder
foreach ($package in 'soundra-apo', 'soundra') {
    cargo build --release -p $package
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
}
