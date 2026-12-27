#!/bin/sh
# Compila e instala Ventanal solo para tu usuario. Con --uninstall lo quita.
set -eu
cd "$(dirname "$0")"
id=dev.waseidel.Ventanal
bin="$HOME/.local/bin/ventanal"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
desktop="$data/applications/$id.desktop"
icon="$data/icons/hicolor/scalable/apps/$id.svg"
service="$data/dbus-1/services/org.freedesktop.FileManager1.service"
if [ "${1:-}" = --uninstall ]; then
    rm -f "$bin" "$desktop" "$icon" "$service"
else
    cargo build --release
    install -Dm755 target/release/ventanal "$bin"
    install -Dm644 "data/$id.svg" "$icon"
    install -d "$data/applications"
    sed "s|^Exec=ventanal|Exec=$bin|" "data/$id.desktop" > "$desktop"
    # «Mostrar en carpeta»: el bus arranca Ventanal si no está abierto.
    install -d "$(dirname "$service")"
    printf '[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=%s --gapplication-service\n' "$bin" > "$service"
fi
update-desktop-database "$data/applications" 2>/dev/null || true
busctl --user call org.freedesktop.DBus / org.freedesktop.DBus ReloadConfig 2>/dev/null || true
