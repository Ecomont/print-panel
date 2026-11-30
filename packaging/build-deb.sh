#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo build --locked --release
binary="${CARGO_TARGET_DIR:-target}/release/print-panel"
version=$("$binary" --version | awk '{print $3}')
architecture=$(dpkg --print-architecture)
working=$(mktemp -d)
trap 'find "$working" -depth -delete' EXIT
trap 'exit 1' HUP INT TERM
staging="$working/debian/print-panel"
install -d "$staging/DEBIAN" "$staging/usr/bin" \
  "$staging/usr/share/applications" "$staging/usr/share/icons/hicolor/scalable/apps" \
  "$staging/usr/share/doc/print-panel" "$staging/etc/xdg/autostart" dist
install -m 0755 "$binary" "$staging/usr/bin/print-panel"
install -d "$working/debian"
printf '%s\n' 'Source: print-panel' '' 'Package: print-panel' 'Architecture: any' 'Description: Print Panel' > "$working/debian/control"
dependency_info=$(cd "$working" && dpkg-shlibdeps -O -e "$staging/usr/bin/print-panel")
dependencies=$(printf '%s\n' "$dependency_info" | sed -n 's/^shlibs:Depends=//p')
test -n "$dependencies"
cat > "$staging/DEBIAN/control" <<CONTROL
Package: print-panel
Version: $version
Section: utils
Priority: optional
Architecture: $architecture
Maintainer: Print Panel contributors <maintainers@localhost>
Depends: $dependencies, librsvg2-common
Recommends: gnome-keyring
Description: Monitor local de impresoras 3D para el escritorio Linux
 Muestra el avance y los avisos de impresión en un AppIndicator.
 Compatible con conexiones Bambu LAN, Moonraker, OctoPrint y PrusaLink.
CONTROL
install -m 0644 packaging/print-panel.desktop "$staging/usr/share/applications/"
install -m 0644 packaging/print-panel-autostart.desktop "$staging/etc/xdg/autostart/print-panel.desktop"
install -m 0644 README.md "$staging/usr/share/doc/print-panel/"
install -d "$staging/usr/share/doc/print-panel/docs"
install -m 0644 CONTRIBUTING.md "$staging/usr/share/doc/print-panel/"
install -m 0644 docs/*.md "$staging/usr/share/doc/print-panel/docs/"
install -m 0644 LICENSE "$staging/usr/share/doc/print-panel/copyright"
"$binary" --export-models "$working/vectors"
install -m 0644 "$working/vectors/generic-open.svg" "$staging/usr/share/icons/hicolor/scalable/apps/print-panel.svg"
dpkg-deb --root-owner-group --build "$staging" "dist/print-panel_${version}_${architecture}.deb"
