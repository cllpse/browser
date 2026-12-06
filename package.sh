#!/usr/bin/env bash
# Builds a release: dist/cllpse-browser-<version>-x86_64.tar.zst. It holds the
# browser, the CEF runtime it runs on (without debug symbols), the .desktop
# entry and icon, license notices, and install.sh (see packaging/).
set -euo pipefail
cd "$(dirname "$0")"
name=cllpse-browser
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
dir=$name-$version-x86_64
out=dist/$dir

# Source paths in the binary (panic messages) read ~/… and ./… instead of
# this machine's. Its own target dir: other flags would rebuild target/release.
RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=." \
  cargo build --release --locked --target-dir target/package

cef_dir=$(dirname "$(find -L .cef -name libcef.so | head -1)")
rm -rf "$out" "$out.tar.zst"
mkdir -p "$out/app"
for f in "$cef_dir"/*; do
  case "$(basename "$f")" in include|cmake|libcef_dll|tests|CMakeLists.txt|*.txt|*.md|archive.json) continue ;; esac
  cp -rL "$f" "$out/app/"
done
install -m755 "target/package/release/$name" "$out/app/$name"
# libcef.so alone carries over a gigabyte of debug symbols.
strip --strip-unneeded "$out/app/libcef.so" "$out/app/libvk_swiftshader.so" "$out/app/libvulkan.so.1"
strip "$out/app/$name"

echo "$version" >"$out/app/VERSION"
cp LICENSE "$out/app/LICENSE"
python3 -I packaging/notices.py "$cef_dir" >"$out/app/THIRD-PARTY-NOTICES.txt"
install -m755 packaging/install.sh "$out/install.sh"
cp "packaging/$name.desktop" "$out/$name.desktop"
cp "assets/$name.svg" "$out/$name.svg"

tar -C dist -cf - "$dir" | zstd -q -19 -T0 -f -o "$out.tar.zst"
(cd dist && sha256sum "$dir.tar.zst" >"$dir.tar.zst.sha256")
du -sh "$out" "$out.tar.zst"
