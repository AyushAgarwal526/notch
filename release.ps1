# Builds the download for a release: target\Notch-<version>-windows-x64.zip
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    & "$PSScriptRoot\toolchain.ps1"
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+)"').Groups[1].Value
    # Rust writes source paths into the program. Keep the ones of this computer out of it.
    $paths = "'--remap-path-prefix=$env:USERPROFILE=home', '--remap-path-prefix=$PSScriptRoot=notch'"
    & "$env:USERPROFILE\.cargo\bin\cargo.exe" build --release --target-dir target\publish `
        --config "target.x86_64-pc-windows-gnullvm.rustflags = [$paths]"
    if ($LASTEXITCODE) { throw 'The build failed.' }
    $exe = Get-Item target\publish\release\notch.exe
    if ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe)) -match [regex]::Escape($env:USERNAME)) {
        throw 'The program still contains your user name.'
    }
    $zip = "target\Notch-$version-windows-x64.zip"
    Compress-Archive $exe, LICENSE, THIRD-PARTY.txt $zip -Force
    "$zip  SHA-256 $((Get-FileHash $zip).Hash.ToLower())"
} finally { Pop-Location }
