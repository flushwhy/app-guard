#!/usr/bin/env sh
# Build one versioned archive with both app binaries and the README.
set -eu

version="${1:-}"
if [ -z "$version" ]; then
  version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' tray/Cargo.toml | head -n 1)"
fi

if ! printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'; then
  echo "invalid version: $version" >&2
  exit 1
fi

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) os=windows ;;
  Linux*)               os=linux ;;
  Darwin*)              os=macos ;;
  *)
    echo "unsupported operating system: $(uname -s)" >&2
    exit 1
    ;;
esac

archive_name="app-guard-$version-$os"
dist_dir="dist"
stage_root="$(mktemp -d "${TMPDIR:-/tmp}/app-guard-package.XXXXXX")"
stage_dir="$stage_root/$archive_name"
archive_path="$dist_dir/$archive_name.tar.gz"

cleanup() {
  rm -rf "$stage_root"
}
trap cleanup EXIT HUP INT TERM

mkdir -p "$dist_dir" "$stage_dir"
cp _build/default/bin/app_guard.exe "$stage_dir/"

if [ -f tray/target/release/appguard-tray.exe ]; then
  cp tray/target/release/appguard-tray.exe "$stage_dir/"
elif [ -f tray/target/release/appguard-tray ]; then
  cp tray/target/release/appguard-tray "$stage_dir/"
else
  echo "tray binary not found; run: cargo build --release --manifest-path tray/Cargo.toml" >&2
  exit 1
fi

cp README.md "$stage_dir/"
tar -czf "$archive_path" -C "$stage_root" "$archive_name"
echo "Packaged $archive_path"
