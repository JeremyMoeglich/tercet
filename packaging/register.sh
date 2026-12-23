#!/bin/sh
# Install the given desktop entry. A type without a chosen default opens in
# whichever app is listed first, and that could now be this one. Settle those
# types on the app they already use.
set -eu
apps="${XDG_DATA_HOME:-"$HOME/.local/share"}/applications"
types=$(sed -n 's/^MimeType=//p' "$1" | tr ';' ' ')
before=
if command -v xdg-mime >/dev/null; then
    for type in $types; do
        app=$(xdg-mime query default "$type" 2>/dev/null || true)
        before="$before $type=${app%%;*}"
    done
fi
install -Dm644 "$1" "$apps/tercet.desktop"
if command -v update-desktop-database >/dev/null; then
    update-desktop-database -q "$apps" || true
fi
for pair in $before; do
    type=${pair%%=*} app=${pair#*=}
    if [ -n "$app" ] && [ "$(xdg-mime query default "$type" 2>/dev/null)" != "$app" ]; then
        xdg-mime default "$app" "$type"
    fi
done
