$ErrorActionPreference = 'Stop'

$dest = Join-Path 'dist' 'app-guard-windows'
New-Item -ItemType Directory -Force -Path $dest | Out-Null

Copy-Item '_build/default/bin/app_guard.exe' $dest
Copy-Item 'tray/target/release/appguard-tray.exe' $dest
Copy-Item 'README.md' $dest

Write-Host "Packaged $dest"
