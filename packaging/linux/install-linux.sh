#!/bin/bash
# Install (or remove) the CompareCaracal file-manager actions for this user.
#
# Usage: install-linux.sh [--uninstall] [nautilus] [dolphin] [nemo] [thunar] [all]
# With no file manager named, every one found on PATH is handled.
# The actions call `comparecaracal` and `comparecaracal-gui`, which must be on
# PATH (the .deb and .rpm packages put them in /usr/bin).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
conf="${XDG_CONFIG_HOME:-$HOME/.config}"
uninstall=0
targets=()
for a in "$@"; do
  case "$a" in
    --uninstall) uninstall=1 ;;
    all) targets=(nautilus dolphin nemo thunar) ;;
    nautilus | dolphin | nemo | thunar) targets+=("$a") ;;
    *) echo "unknown argument: $a" >&2; exit 2 ;;
  esac
done
if [ "${#targets[@]}" -eq 0 ]; then
  for t in nautilus dolphin nemo thunar; do
    command -v "$t" >/dev/null 2>&1 && targets+=("$t")
  done
fi
if [ "${#targets[@]}" -eq 0 ]; then
  echo "No supported file manager found. Name one: nautilus dolphin nemo thunar." >&2
  exit 1
fi

copy() { # copy <src> <dest-dir> [mode]
  mkdir -p "$2"
  install -m "${3:-644}" "$1" "$2/"
  echo "installed $2/$(basename "$1")"
}
remove() {
  if [ -e "$1" ]; then rm -f "$1" && echo "removed $1"; fi
}

thunar_install() {
  local uca="$conf/Thunar/uca.xml" snippet="$here/thunar/comparecaracal-uca.xml"
  mkdir -p "$(dirname "$uca")"
  if [ ! -f "$uca" ]; then
    { echo '<?xml version="1.0" encoding="UTF-8"?>'; echo '<actions>'
      cat "$snippet"; echo '</actions>'; } >"$uca"
  elif grep -q 'comparecaracal-compare-' "$uca"; then
    echo "Thunar actions already present in $uca"
    return
  else
    cp "$uca" "$uca.bak-comparecaracal"
    # Insert the snippet before the closing </actions>.
    awk -v snip="$snippet" '
      /<\/actions>/ && !done { while ((getline l < snip) > 0) print l; done = 1 }
      { print }' "$uca.bak-comparecaracal" >"$uca"
  fi
  echo "installed Thunar actions in $uca (restart Thunar: thunar -q)"
}
thunar_uninstall() {
  local uca="$conf/Thunar/uca.xml"
  [ -f "$uca" ] || return 0
  grep -q 'comparecaracal-' "$uca" || return 0
  cp "$uca" "$uca.bak-comparecaracal"
  # Drop every <action> block whose unique-id starts with comparecaracal-.
  awk '
    /^[ \t]*<action>/ { buf = $0 "\n"; inblk = 1; next }
    inblk { buf = buf $0 "\n"
            if ($0 ~ /<\/action>/) { if (buf !~ /<unique-id>comparecaracal-/) printf "%s", buf; inblk = 0; buf = "" }
            next }
    { print }' "$uca.bak-comparecaracal" >"$uca"
  echo "removed Thunar actions from $uca"
}

for t in "${targets[@]}"; do
  case "$t:$uninstall" in
    nautilus:0) copy "$here/nautilus/comparecaracal-nautilus.py" "$data/nautilus-python/extensions"
                echo "restart Nautilus: nautilus -q" ;;
    nautilus:1) remove "$data/nautilus-python/extensions/comparecaracal-nautilus.py" ;;
    dolphin:0) for f in "$here"/dolphin/*.desktop; do copy "$f" "$data/kio/servicemenus" 755; done ;;
    dolphin:1) for f in "$here"/dolphin/*.desktop; do remove "$data/kio/servicemenus/$(basename "$f")"; done ;;
    nemo:0) for f in "$here"/nemo/*.nemo_action; do copy "$f" "$data/nemo/actions"; done ;;
    nemo:1) for f in "$here"/nemo/*.nemo_action; do remove "$data/nemo/actions/$(basename "$f")"; done ;;
    thunar:0) thunar_install ;;
    thunar:1) thunar_uninstall ;;
  esac
done
