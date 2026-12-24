# Installs the Rust toolchain that rust-toolchain.toml asks for, if it is missing. Rust would do that
# by itself, but refuses when the computer's usual toolchain is another one, although this one runs.
$ErrorActionPreference = 'Stop'
$rustup = "$env:USERPROFILE\.cargo\bin\rustup.exe"
if (-not (Test-Path $rustup)) { throw 'Install rustup from https://rustup.rs first.' }
$name = [regex]::Match((Get-Content "$PSScriptRoot\rust-toolchain.toml" -Raw), 'channel = "(.+)"').Groups[1].Value
if (-not (& $rustup toolchain list | Select-String -SimpleMatch $name)) {
    & $rustup toolchain install $name --profile minimal --force-non-host
    if ($LASTEXITCODE) { throw "Could not install $name." }
}
