#!/bin/sh
set -eu
cd "$(dirname "$0")"
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
bin="$HOME/.local/bin"
install -Dm755 tercet "$bin/tercet"
install -Dm644 icons/tercet.svg "$data/icons/hicolor/scalable/apps/tercet.svg"
for icon in icons/*.png; do
    size=$(basename "$icon" .png)
    install -Dm644 "$icon" "$data/icons/hicolor/${size}x${size}/apps/tercet.png"
done
install -Dm644 tercet.desktop "$data/applications/tercet.desktop"
for file in LICENSE-* THIRD-PARTY.txt; do
    install -Dm644 "$file" "$data/tercet/licenses/$file"
done
printf 'Installed %s\n' "$bin/tercet"
case ":${PATH}:" in
    *:"$bin":*) ;;
    *) printf 'Add %s to PATH in your desktop session to launch tercet.\n' "$bin" ;;
esac
