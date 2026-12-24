# Builds Notch, installs or updates it for the current user, and starts it. The first time it also
# makes it start with Windows.
$ErrorActionPreference = 'Stop'
$dir = "$env:LOCALAPPDATA\Programs\Notch"
Push-Location $PSScriptRoot # cargo reads the toolchain and linker settings from here
try {
    & "$PSScriptRoot\toolchain.ps1"
    & "$env:USERPROFILE\.cargo\bin\cargo.exe" build --release
    if ($LASTEXITCODE) { throw 'The build failed.' }
} finally { Pop-Location }

$running = Get-Process notch -ErrorAction SilentlyContinue | Where-Object Path -eq "$dir\notch.exe"
if ($running) { $running | Stop-Process -PassThru | Wait-Process }
New-Item -ItemType Directory -Force $dir | Out-Null
$first = -not (Test-Path "$dir\notch.exe") # an update leaves "Start with Windows" as it is
Copy-Item "$PSScriptRoot\target\release\notch.exe" $dir
if ($first) {
    Set-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' Notch "`"$dir\notch.exe`""
}
Start-Process "$dir\notch.exe"
"Installed to $dir and started."
