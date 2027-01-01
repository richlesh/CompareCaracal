#!/bin/bash
# Install the "Compare with CompareCaracal" Finder Quick Action for this user.
# Usage: install-quick-action.sh [--uninstall]
set -euo pipefail

name="Compare with CompareCaracal.workflow"
here="$(cd "$(dirname "$0")" && pwd)"
dest="$HOME/Library/Services"

if [ "${1:-}" = "--uninstall" ]; then
  if [ -d "$dest/$name" ]; then
    rm -r "${dest:?}/$name"
    echo "Removed $dest/$name"
  else
    echo "Not installed."
  fi
else
  mkdir -p "$dest"
  rm -rf "${dest:?}/$name"
  cp -R "$here/$name" "$dest/"
  # Make Finder pick the new service up without logging out.
  /System/Library/CoreServices/pbs -update 2>/dev/null || true
  echo "Installed $dest/$name"
  echo "Right-click two items in Finder > Quick Actions > Compare with CompareCaracal."
  echo "If it is not listed, enable it in System Settings > Privacy & Security >"
  echo "Extensions > Finder."
fi
