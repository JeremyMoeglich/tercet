#!/bin/sh
# Install the files beside this script for the current user.
set -eu
cd "$(dirname "$0")"
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
bin="$HOME/.local/bin"
theme="$data/icons/hicolor"
apps="$data/applications"
install -Dm755 tercet "$bin/tercet"

# Some desktop SVG readers ignore the artwork's clips. Install only the PNGs
# and remove the SVG of an older version.
rm -f "$theme/scalable/apps/tercet.svg"
for icon in icons/*.png; do
    size=$(basename "$icon" .png)
    install -Dm644 "$icon" "$theme/${size}x${size}/apps/tercet.png"
done
touch "$theme"

# A type without a chosen default opens in whichever app is listed first, and
# that could now be this one. Settle those types on the app they already use.
before=
if command -v xdg-mime >/dev/null; then
    for type in $(sed -n 's/^MimeType=//p' tercet.desktop | tr ';' ' '); do
        app=$(xdg-mime query default "$type" 2>/dev/null || true)
        before="$before $type=${app%%;*}"
    done
fi
# Desktops hide an entry whose program isn't on their PATH. Name it in full.
mkdir -p "$apps"
rm -f "$apps/tercet.desktop"
{
    grep -v '^Exec=' tercet.desktop
    printf 'Exec="%s" %%f\n' "$bin/tercet"
} >"$apps/tercet.desktop"
if command -v update-desktop-database >/dev/null; then
    update-desktop-database -q "$apps" || true
fi
# xdg-mime can't save its choice without this folder.
mkdir -p "${XDG_CONFIG_HOME:-"$HOME/.config"}"
for pair in $before; do
    type=${pair%%=*} app=${pair#*=}
    if [ -n "$app" ] && [ "$(xdg-mime query default "$type" 2>/dev/null)" != "$app" ]; then
        xdg-mime default "$app" "$type" || true
    fi
done

for file in LICENSE-* THIRD-PARTY.txt; do
    # Only a release collects the third-party notices.
    [ ! -e "$file" ] || install -Dm644 "$file" "$data/tercet/licenses/$file"
done
printf 'Installed %s\n' "$bin/tercet"
case ":${PATH}:" in
    *:"$bin":*) ;;
    *) printf 'Add %s to PATH to run tercet in a terminal.\n' "$bin" ;;
esac
