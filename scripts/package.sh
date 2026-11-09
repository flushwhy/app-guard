#!/usr/bin/env sh
# Stage the engine and the tray front-end together for distribution.
set -eu

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) os=windows ;;
  Linux*)               os=linux ;;
  Darwin*)              os=macos ;;
  *)                    os=unknown ;;
esac

dest="dist/app-guard-$os"
mkdir -p "$dest"

cp _build/default/bin/app_guard.exe "$dest/"

if [ -f tray/target/release/appguard-tray.exe ]; then
  cp tray/target/release/appguard-tray.exe "$dest/"
elif [ -f tray/target/release/appguard-tray ]; then
  cp tray/target/release/appguard-tray "$dest/"
else
  echo "tray binary not found; run: cargo build --release --manifest-path tray/Cargo.toml" >&2
  exit 1
fi

cp README.md "$dest/"
echo "Packaged $dest"
