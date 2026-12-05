#!/usr/bin/env bash
# Builds the spike and runs it from target/bundle, next to the CEF runtime
# (libcef.so, *.pak, icudtl.dat, locales/, …). Usage: ./run.sh [url]
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --quiet
cef_dir=$(dirname "$(find target/release/build/cef-dll-sys -path '*cef_linux_x86_64/libcef.so' | head -1)")
mkdir -p target/bundle
for f in "$cef_dir"/*; do
  case "$(basename "$f")" in include|cmake|libcef_dll|tests|CMakeLists.txt|*.txt|*.md|*.html) continue ;; esac
  ln -sfn "$(realpath "$f")" "target/bundle/$(basename "$f")"
done
cp target/release/cef-gpui target/bundle/cef-gpui
exec target/bundle/cef-gpui "$@"
