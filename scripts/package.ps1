param(
  [string] $Version
)

$ErrorActionPreference = 'Stop'

if ([string]::IsNullOrWhiteSpace($Version)) {
  $manifest = Get-Content 'tray/Cargo.toml' -Raw
  if ($manifest -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw 'Could not read the package version from tray/Cargo.toml.'
  }

  $Version = $Matches[1]
}

if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$') {
  throw "Invalid version: $Version"
}

$archiveName = "app-guard-$Version-windows"
$distDir = 'dist'
$archivePath = Join-Path $distDir "$archiveName.zip"
$stageRoot = Join-Path ([IO.Path]::GetTempPath()) ("app-guard-package-" + [guid]::NewGuid().ToString('N'))
$stageDir = Join-Path $stageRoot $archiveName

New-Item -ItemType Directory -Force -Path $distDir, $stageDir | Out-Null

try {
  Copy-Item '_build/default/bin/app_guard.exe' $stageDir
  Copy-Item 'tray/target/release/appguard-tray.exe' $stageDir
  Copy-Item 'README.md' $stageDir

  if (Test-Path $archivePath) {
    Remove-Item $archivePath -Force
  }

  Compress-Archive -Path $stageDir -DestinationPath $archivePath
  Write-Host "Packaged $archivePath"
} finally {
  Remove-Item $stageRoot -Recurse -Force -ErrorAction SilentlyContinue
}
