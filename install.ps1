# Builds Notch, installs it for the current user, makes it start with Windows, and starts it.
$ErrorActionPreference = 'Stop'
$dir = "$env:LOCALAPPDATA\Programs\Notch"
Push-Location $PSScriptRoot # cargo reads the toolchain and linker settings from here
try {
    & "$env:USERPROFILE\.cargo\bin\cargo.exe" build --release
    if ($LASTEXITCODE) { throw 'The build failed.' }
} finally { Pop-Location }

$running = Get-Process notch -ErrorAction SilentlyContinue | Where-Object Path -eq "$dir\notch.exe"
if ($running) { $running | Stop-Process -PassThru | Wait-Process }
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item "$PSScriptRoot\target\release\notch.exe" $dir
Set-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' Notch "`"$dir\notch.exe`""
Start-Process "$dir\notch.exe"
"Installed to $dir and started."
