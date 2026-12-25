#!/bin/sh
# Install Dizzy Spell for this user, no root needed: the programs in ~/.local/bin, a menu
# entry and its icon, and with --dz the `dz` jump command in your shells.
#
#   ./install.sh            install (or update) from this folder
#   ./install.sh --dz       also add `dz` to your shells (dizzy init --install)
#   ./install.sh --uninstall
#
# PREFIX (default ~/.local) moves everything: $PREFIX/bin, $PREFIX/share/...
# Your index and history stay in ~/.local/share/dizzy-spell, your settings in
# ~/.config/dizzy-spell; --uninstall leaves them.
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
prefix=${PREFIX:-$HOME/.local}
bin=$prefix/bin
apps=${XDG_DATA_HOME:-$prefix/share}/applications
icons=${XDG_DATA_HOME:-$prefix/share}/icons/hicolor
autostart=${XDG_CONFIG_HOME:-$HOME/.config}/autostart/dizzy-spell.desktop

dz=no
action=install
for a in "$@"; do
    case $a in
        --dz) dz=yes ;;
        --uninstall) action=uninstall ;;
        -h|--help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "install.sh: unknown option $a" >&2; exit 2 ;;
    esac
done

refresh() {
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$apps" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$icons" 2>/dev/null || true
}

if [ "$action" = uninstall ]; then
    if [ -x "$bin/dizzy" ]; then
        "$bin/dizzy" init --uninstall || true
    fi
    rm -f "$bin/dizzy" "$bin/dizzy-spell" "$apps/dizzy-spell.desktop" "$autostart"
    rm -f "$icons/scalable/apps/dizzy-spell.svg"
    for s in 16 22 24 32 48 64 128 256 512; do
        rm -f "$icons/${s}x${s}/apps/dizzy-spell.png"
    done
    refresh
    echo "Removed Dizzy Spell. Your index and history are still in ${XDG_DATA_HOME:-$HOME/.local/share}/dizzy-spell, your settings in ${XDG_CONFIG_HOME:-$HOME/.config}/dizzy-spell."
    exit 0
fi

mkdir -p "$bin" "$apps" "$icons/scalable/apps"
for b in dizzy dizzy-spell; do
    # Through a new file and a rename, so a running copy keeps its own.
    cp "$here/$b" "$bin/.$b.new"
    chmod 755 "$bin/.$b.new"
    mv -f "$bin/.$b.new" "$bin/$b"
done
sed "s|^Exec=dizzy-spell|Exec=\"$bin/dizzy-spell\"|" "$here/dizzy-spell.desktop" > "$apps/dizzy-spell.desktop"
cp "$here/icons/dizzy-spell.svg" "$icons/scalable/apps/dizzy-spell.svg"
for f in "$here"/icons/dizzy-spell-*.png; do
    [ -e "$f" ] || continue
    s=${f##*-}; s=${s%.png}
    mkdir -p "$icons/${s}x${s}/apps"
    cp "$f" "$icons/${s}x${s}/apps/dizzy-spell.png"
done
refresh
echo "Installed dizzy and dizzy-spell in $bin, and Dizzy Spell in the applications menu."

case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "Note: $bin is not on your PATH. Add it in your shell's startup file to run dizzy from a terminal." ;;
esac
if [ "$dz" = yes ]; then
    "$bin/dizzy" init --install
else
    echo "To jump to folders with dz, run: $bin/dizzy init --install"
fi
echo "To start it when you sign in, turn on \"Start when you sign in\" in its Settings."
