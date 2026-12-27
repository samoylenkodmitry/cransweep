#!/usr/bin/env bash
# Builds target/release/cransweep-<version>-linux-<machine>.tar.gz from a release build and
# assets/icon.png. The archive holds the folders bin and share, so it unpacks into ~/.local or
# /usr/local. With --install the script also unpacks it into ~/.local.
#
# CRANSWEEP_VERSION sets the version in the name. It defaults to the version in Cargo.toml.
# The script needs ImageMagick for the sizes of the icon.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release --locked

id=dev.cranpose.cransweep
version="${CRANSWEEP_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
name="cransweep-${version}-linux-$(uname -m)"
out="${CARGO_TARGET_DIR:-target}/release"
archive="$out/$name.tar.gz"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
root="$work/$name"

install -Dm755 "$out/cransweep" "$root/bin/cransweep"
install -Dm644 LICENSE "$root/share/licenses/cransweep/LICENSE"
install -Dm644 LICENSE-MIT "$root/share/licenses/cransweep/LICENSE-MIT"
magick="$(command -v magick || command -v convert)"
for size in 48 128 256 512; do
  icons="$root/share/icons/hicolor/${size}x${size}/apps"
  mkdir -p "$icons"
  "$magick" assets/icon.png -resize "${size}x${size}" -strip "$icons/$id.png"
done
mkdir -p "$root/share/applications"
# The desktop often starts without ~/.local/bin in PATH. An entry whose program is not in PATH does
# not show in the menu.
start='sh -c "PATH=\\$HOME/.local/bin:\\$PATH; exec cransweep"'
# Cranpose gives a window on X11 the name of the program as its class
cat > "$root/share/applications/$id.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Cransweep
GenericName=Disk Cleaner
Comment=Finds the disk trash that comes back and deletes it on request
Exec=$start
Icon=$id
Terminal=false
Categories=System;FileTools;
Keywords=disk;clean;cache;build;trash;space;
StartupWMClass=cransweep
DESKTOP

# Files only: tar sets the rights of each folder that an archive names, also of one that is there
(cd "$work" && find "$name" -type f | LC_ALL=C sort) > "$work/files"
tar --owner=0 --group=0 --mode=go-w -czf "$archive" -C "$work" -T "$work/files"
echo "built $archive"

if [[ "${1:-}" == "--install" ]]; then
  mkdir -p "$HOME/.local"
  tar -xzf "$archive" --strip-components=1 -C "$HOME/.local"
  echo "installed $HOME/.local/bin/cransweep"
fi
