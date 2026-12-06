#!/usr/bin/env bash
# Installs cllpse-browser for the current user from this folder, or updates an
# earlier install. No root needed.
#
#   ./install.sh              install or update
#   ./install.sh --uninstall  remove it; your profile and cache stay
#
# The browser goes to ~/.local/lib/cllpse-browser, with a link in ~/.local/bin,
# and the app launcher finds it through its .desktop entry and icon.
set -euo pipefail
name=cllpse-browser
src=$(cd "$(dirname "$0")" && pwd)
data=${XDG_DATA_HOME:-$HOME/.local/share}
app=$HOME/.local/lib/$name
bin=$HOME/.local/bin/$name
desktop=$data/applications/$name.desktop
icon=$data/icons/hicolor/scalable/apps/$name.svg

refresh() {
  if command -v update-desktop-database >/dev/null; then
    update-desktop-database -q "$data/applications" || true
  fi
  if command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -q -f -t "$data/icons/hicolor" || true
  fi
}

if [ "${1:-}" = --uninstall ]; then
  rm -rf "$app"
  rm -f "$bin" "$desktop" "$icon"
  refresh
  echo "Removed $name. Your profile is still in $data/$name."
  exit
fi

if [ "$(uname -m)" != x86_64 ]; then
  echo "$name needs an x86-64 machine." >&2
  exit 1
fi

# Copied whole before the old install goes, so a failed copy leaves it intact.
rm -rf "$app.new"
mkdir -p "$app.new"
cp -a "$src/app/." "$app.new/"
rm -rf "$app"
mv "$app.new" "$app"

mkdir -p "$(dirname "$bin")" "$(dirname "$desktop")" "$(dirname "$icon")"
ln -sfn "$app/$name" "$bin"
sed "s|@BIN@|$app/$name|" "$src/$name.desktop" >"$desktop"
cp "$src/$name.svg" "$icon"
refresh
echo "Installed $name $(cat "$app/VERSION"). Start it from the app launcher, or run $name."
