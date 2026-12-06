#!/usr/bin/env bash
# Builds the browser and runs it from target/bundle, next to the CEF runtime
# (libcef.so, *.pak, icudtl.dat, locales/, ...).
# Usage: ./run.sh [url or search]   (set PROFILE=debug for a debug build)
set -euo pipefail
cd "$(dirname "$0")"
profile=${PROFILE:-release}
if [ "$profile" = release ]; then cargo build --release --quiet; else cargo build --quiet; fi
cef_dir=$(dirname "$(find -L .cef -name libcef.so | head -1)")
bundle=target/bundle-$profile
mkdir -p "$bundle"
for f in "$cef_dir"/*; do
  case "$(basename "$f")" in include|cmake|libcef_dll|tests|CMakeLists.txt|*.txt|*.md|*.html|archive.json) continue ;; esac
  ln -sfn "$(realpath "$f")" "$bundle/$(basename "$f")"
done
cp "target/$profile/cllpse-browser" "$bundle/cllpse-browser"
exec "$bundle/cllpse-browser" "$@"
