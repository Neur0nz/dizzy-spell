#!/bin/sh
# Install a release's download on this machine, use it once, and take it out again. For a machine
# that is thrown away, such as the release workflow's containers: it installs system packages.
#
#   try-install.sh dizzy-spell-linux-x86_64.rpm 0.5.0
#   try-install.sh dizzy-spell-linux-x86_64.tar.gz 0.5.0
set -eu

file=$1
version=$2
HOME=$(mktemp -d)
export HOME
unset XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME || true
tmp=$(mktemp -d)
x=
trap '[ -z "$x" ] || kill "$x" 2>/dev/null || true' EXIT

case $file in
    *.rpm)
        dnf install -y --setopt=install_weak_deps=False "$file" xorg-x11-server-Xvfb
        take_out() { dnf remove -y dizzy-spell; }
        left=/usr/bin/dizzy-spell
        ;;
    *.tar.gz)
        apt-get update -q
        apt-get install -yq --no-install-recommends xvfb \
            libx11-xcb1 libxcursor1 libxi6 libxkbcommon-x11-0
        tar -xzf "$file" -C "$tmp"
        "$tmp"/dizzy-spell-linux-x86_64/install.sh
        PATH=$HOME/.local/bin:$PATH
        take_out() { "$tmp"/dizzy-spell-linux-x86_64/install.sh --uninstall; }
        left=$HOME/.local/bin/dizzy-spell
        ;;
    *) echo "try-install.sh: neither an .rpm nor a .tar.gz: $file" >&2; exit 2 ;;
esac

said=$(dizzy --version)
[ "$said" = "dizzy $version" ] || { echo "dizzy --version says \"$said\", not $version" >&2; exit 1; }

# The window reads the home folder and saves its index; then `dizzy` answers from that.
mkdir -p "$HOME/Documents"
: > "$HOME/Documents/quarterly otter report.txt"
Xvfb :77 -screen 0 1280x800x24 -nolisten tcp &
x=$!
n=0
until [ -e /tmp/.X11-unix/X77 ]; do
    n=$((n + 1))
    [ "$n" -lt 30 ] || { echo "no X server after 30 s" >&2; exit 1; }
    sleep 1
done
DISPLAY=:77 dizzy-spell &
window=$!
n=0
until [ -n "$(ls -A "$HOME/.local/share/dizzy-spell/index" 2>/dev/null)" ]; do
    kill -0 "$window" || { echo "the window closed by itself" >&2; exit 1; }
    n=$((n + 1))
    [ "$n" -lt 60 ] || { echo "no saved index after a minute" >&2; exit 1; }
    sleep 1
done
sleep 5
kill "$window"
wait "$window" || true
if [ -e "$HOME/.local/share/dizzy-spell/crash.log" ]; then
    cat "$HOME/.local/share/dizzy-spell/crash.log" >&2
    exit 1
fi
[ "$(dizzy quarterly otter)" = "$HOME/Documents/quarterly otter report.txt" ] || {
    echo "dizzy does not find the file:" >&2
    dizzy quarterly otter >&2
    exit 1
}

take_out
[ ! -e "$left" ] || { echo "$left is still there" >&2; exit 1; }
echo "$file: installs, finds a file, and goes again"
