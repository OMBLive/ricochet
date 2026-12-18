#!/bin/sh
# Install Ricochet for the current user from an extracted release tarball.
set -eu

PREFIX="${PREFIX:-$HOME/.local}"
HERE="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"

install -d "$PREFIX/bin" "$PREFIX/share/applications" \
  "$PREFIX/share/icons/hicolor/scalable/apps" \
  "$PREFIX/share/icons/hicolor/256x256/apps" \
  "$PREFIX/share/metainfo" "$PREFIX/share/doc/ricochet"

install -m 755 "$HERE/ricochet" "$PREFIX/bin/ricochet"
install -d "$PREFIX/lib/ricochet"
if [ -d "$HERE/lib" ]; then
  install -m 644 "$HERE/lib/"* "$PREFIX/lib/ricochet/"
fi
install -m 644 "$HERE/live.omb.Ricochet.desktop" "$PREFIX/share/applications/live.omb.Ricochet.desktop"
install -m 644 "$HERE/live.omb.Ricochet.svg" "$PREFIX/share/icons/hicolor/scalable/apps/live.omb.Ricochet.svg"
install -m 644 "$HERE/live.omb.Ricochet-256.png" "$PREFIX/share/icons/hicolor/256x256/apps/live.omb.Ricochet.png"
install -m 644 "$HERE/live.omb.Ricochet.metainfo.xml" "$PREFIX/share/metainfo/live.omb.Ricochet.metainfo.xml"
install -m 644 "$HERE/LICENSE" "$HERE/THIRD_PARTY_NOTICES.md" "$HERE/README.md" "$PREFIX/share/doc/ricochet/"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$PREFIX/share/applications" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t "$PREFIX/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "Installed Ricochet into $PREFIX. Make sure $PREFIX/bin is on your PATH, then run: ricochet"
