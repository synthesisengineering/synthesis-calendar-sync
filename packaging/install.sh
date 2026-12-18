#!/bin/sh
# User-local install from the extracted Linux archive.
set -eu
directory=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
prefix="${XDG_DATA_HOME:-$HOME/.local/share}"
lib="$prefix/synthesis-calendar-sync"
bin="$HOME/.local/bin"
mkdir -p "$lib" "$bin" "$prefix/applications" "$prefix/icons/hicolor/256x256/apps"
for program in synthesis-calendar-sync synthesis-calendar-sync-desktop; do
    if { [ -e "$bin/$program" ] || [ -L "$bin/$program" ]; } && [ "$(readlink "$bin/$program" || true)" != "$lib/$program" ]; then
        echo "An existing command at $bin/$program belongs to another installation." >&2
        exit 1
    fi
done
for program in synthesis-calendar-sync synthesis-calendar-sync-desktop; do
    install -m 755 "$directory/bin/$program" "$lib/$program"
    ln -sfn "$lib/$program" "$bin/$program"
done
model="smollm2-135m-12fd25f7"
if [ -d "$directory/bin/$model" ]; then
    test ! -L "$lib/$model"
    mkdir -p "$lib/$model"
    for file in model.safetensors tokenizer.json NOTICE.txt; do
        install -m 644 "$directory/bin/$model/$file" "$lib/$model/$file"
    done
fi
install -m 644 "$directory/calendar-sync.png" "$prefix/icons/hicolor/256x256/apps/org.synthesiswork.CalendarSync.png"
install -m 755 "$directory/uninstall.sh" "$lib/uninstall.sh"
if [ "$prefix" = "$HOME/.local/share" ]; then
    startup="$bin/synthesis-calendar-sync-desktop"
else
    startup="$lib/synthesis-calendar-sync-desktop"
fi
# Desktop files have their own quoting syntax. Escape executable-path characters
# there so an XDG directory containing spaces, quotes or a dollar sign works.
desktop_exec=$(printf '%s' "$startup" | sed 's/[\\"$`]/\\&/g;s/%/%%/g')
while IFS= read -r line; do
    case "$line" in
        Exec=*) printf 'Exec="%s"\n' "$desktop_exec" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < "$directory/calendar-sync.desktop" > "$prefix/applications/org.synthesiswork.CalendarSync.desktop"
printf 'Installed Synthesis Calendar in %s. Open it from your applications menu.\n' "$lib"
case ":$PATH:" in *":$bin:"*) ;; *) printf 'For terminal access, add %s to PATH.\n' "$bin";; esac
