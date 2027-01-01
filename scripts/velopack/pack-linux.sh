#!/usr/bin/env bash
set -euo pipefail
umask 022

usage() {
  echo 'usage: pack-linux.sh <absolute-empty-work-directory> [--pack-id <id>] [--version <x.y.z>] [--binary <path>]' >&2
  exit 2
}
[[ $# -ge 1 ]] || usage
work="$1"; shift
pack_id=RemnifoldApp; version=''; binary=''
while [[ $# -gt 0 ]]; do
  case "$1" in
    --pack-id) [[ $# -ge 2 ]] || usage; pack_id="$2"; shift ;;
    --version) [[ $# -ge 2 ]] || usage; version="$2"; shift ;;
    --binary) [[ $# -ge 2 ]] || usage; binary="$2"; shift ;;
    *) usage ;;
  esac
  shift
done

[[ "$work" = /* ]] || { echo 'Specify an absolute path.' >&2; exit 1; }
[[ -d "$work" && ! -L "$work" && -z "$(ls -A "$work")" ]] || { echo 'The work directory must be an empty, ordinary directory.' >&2; exit 1; }
[[ "$(uname -s)" = Linux ]] || { echo 'Pack on Linux.' >&2; exit 1; }
[[ "$pack_id" =~ ^[A-Za-z][A-Za-z0-9]*$ ]] || { echo 'The packId must be alphanumeric.' >&2; exit 1; }
[[ -z "$version" || "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'The version must be x.y.z.' >&2; exit 1; }
if [[ -n "$binary" ]]; then
  [[ "$binary" = /* && -f "$binary" ]] || { echo 'The binary must be an absolute path to an existing file.' >&2; exit 1; }
fi
vpk_expected="$(sed -n 's/^velopack *=.*version *= *"=\{0,1\}\([^"]*\)".*/\1/p' "$(dirname "$0")/../../native/Cargo.toml" | head -n 1)"
[[ -n "$vpk_expected" ]] || { echo 'Could not read the velopack crate version from native/Cargo.toml.' >&2; exit 1; }
vpk_help="$(vpk --skip-updates --help 2>&1 | sed $'s/\x1b\\[[0-9;]*m//g')"
grep -qF "Velopack CLI $vpk_expected" <<<"$vpk_help" || { echo "Velopack CLI $vpk_expected (the velopack crate version in native/Cargo.toml) is required. Install the latest stable vpk and update the velopack crate to it (re-check native/src/app_update/trust.rs against the new nupkg layout)." >&2; exit 1; }
command -v mksquashfs >/dev/null || { echo 'mksquashfs is required (sudo apt install squashfs-tools).' >&2; exit 1; }
command -v file >/dev/null || { echo 'file is required.' >&2; exit 1; }
command -v python3 >/dev/null || { echo 'python3 is required.' >&2; exit 1; }

case "$(uname -m)" in
  x86_64) target=x86_64-unknown-linux-gnu; channel=linux-x64; machine='x86-64' ;;
  aarch64) target=aarch64-unknown-linux-gnu; channel=linux-arm64; machine='aarch64' ;;
  *) echo 'Unsupported CPU.' >&2; exit 1 ;;
esac

repo="$(cd "$(dirname "$0")/../.." && pwd -P)"
case "$work/" in
  "$repo/"*) echo 'The work directory must be outside the repository.' >&2; exit 1 ;;
esac
mkdir "$work/payload" "$work/packages" "$work/tmp"
export TMPDIR="$work/tmp"
cd "$repo"
if [[ -z "$version" ]]; then
  version="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print([p for p in json.load(sys.stdin)["packages"] if p["name"]=="remnifold"][0]["version"])')"
fi
if [[ -n "$binary" ]]; then
  cp "$binary" "$work/payload/remnifold"
else
  cargo xtask prepare
  cargo build --locked --release --target "$target" --target-dir "$work/target" --bin remnifold
  cp "$work/target/$target/release/remnifold" "$work/payload/remnifold"
fi
chmod 755 "$work/payload/remnifold"
description="$(file -b "$work/payload/remnifold")"
grep -q "ELF 64-bit.*$machine" <<<"$description" || { echo "The executable is not a $machine ELF: $description" >&2; exit 1; }

vpk --skip-updates pack \
  --packId "$pack_id" --packTitle Remnifold --packAuthors Kagayoi \
  --packVersion "$version" --channel "$channel" --runtime "$channel" \
  --mainExe remnifold --packDir "$work/payload" --outputDir "$work/packages" \
  --icon "$repo/assets/icon/remnifold.png" \
  --delta None

packages="$work/packages"
nupkg="$packages/$pack_id-$version-$channel-full.nupkg"
appimage="$packages/$pack_id-$channel.AppImage"
for required in "releases.$channel.json" "$(basename "$nupkg")" "$(basename "$appimage")"; do
  [[ -f "$packages/$required" ]] || { echo "Expected output was not generated: $required" >&2; ls -la "$packages" >&2; exit 1; }
done
chmod 755 "$appimage"
cp "$appimage" "$packages/$pack_id-$version-$channel.AppImage"

python3 - "$nupkg" <<'PY'
import sys, zipfile
names = zipfile.ZipFile(sys.argv[1]).namelist()
for name in names:
    if "\\" in name or ":" in name or name.startswith("/") or ".." in name.split("/"):
        sys.exit(f"Entry name not allowed: {name}")
appimages = [n for n in names if n.startswith("lib/app/") and "/" not in n[len("lib/app/"):] and n.lower().endswith(".appimage")]
if len(appimages) != 1:
    sys.exit(f"The package must contain exactly one AppImage: {appimages}")
PY
echo 'Unsigned AppImage package (Linux trusts HTTPS and the feed hashes; see trust.rs).'
ls -la "$packages"
sha256sum "$packages"/*.AppImage "$packages"/*.nupkg
