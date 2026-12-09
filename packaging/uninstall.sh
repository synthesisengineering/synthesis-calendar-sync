#!/bin/sh
set -eu
prefix="${XDG_DATA_HOME:-$HOME/.local/share}"
lib="$prefix/synthesis-calendar-sync"
bin="$HOME/.local/bin"
unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/synthesis-calendar-sync.service"
if [ -f "$unit" ] && grep -Fq "Synthesis Calendar Sync managed background worker" "$unit" && grep -Fq "$lib/synthesis-calendar-sync" "$unit"; then
    "$lib/synthesis-calendar-sync" service uninstall
fi
for program in synthesis-calendar-sync synthesis-calendar-sync-desktop; do
    if [ "$(readlink "$bin/$program" || true)" = "$lib/$program" ]; then rm "$bin/$program"; fi
done
rm -f "$prefix/applications/org.synthesiswork.CalendarSync.desktop" \
    "$prefix/icons/hicolor/256x256/apps/org.synthesiswork.CalendarSync.png" \
    "$lib/synthesis-calendar-sync" "$lib/synthesis-calendar-sync-desktop" "$lib/uninstall.sh"
rmdir "$lib" 2>/dev/null || true
printf '%s\n' 'Removed the application. Your local calendar settings are preserved.'
