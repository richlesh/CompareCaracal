"""Nautilus (Files) extension: compare two selected items with CompareCaracal.

Needs nautilus-python (python3-nautilus / nautilus-python). Install with
packaging/linux/install-linux.sh, then restart Nautilus (`nautilus -q`).

Two selected items: "Compare with CompareCaracal".
One selected item: "Select Left to Compare", then "Compare with Selected" on
the second item (the state is kept by `comparecaracal pick`).
"""

import subprocess

from gi.repository import GObject, Nautilus

GUI = "comparecaracal-gui"
CLI = "comparecaracal"


def _paths(files):
    out = []
    for f in files:
        loc = f.get_location()
        path = loc.get_path() if loc is not None else None
        if path is None:  # remote location (sftp:, smb:, ...) without a local path
            return []
        out.append(path)
    return out


def _run(*cmd):
    try:
        subprocess.Popen(list(cmd))
    except OSError:
        pass


class CompareCaracalExtension(GObject.GObject, Nautilus.MenuProvider):
    def _items(self, files):
        paths = _paths(files)
        items = []
        if len(paths) == 2:
            item = Nautilus.MenuItem(
                name="CompareCaracal::compare",
                label="Compare with CompareCaracal",
            )
            item.connect("activate", lambda _m: _run(GUI, *paths))
            items.append(item)
        elif len(paths) == 1:
            left = Nautilus.MenuItem(
                name="CompareCaracal::select_left",
                label="Select Left to Compare",
            )
            left.connect("activate", lambda _m: _run(CLI, "pick", paths[0]))
            second = Nautilus.MenuItem(
                name="CompareCaracal::compare_with_selected",
                label="Compare with Selected",
            )
            second.connect(
                "activate", lambda _m: _run(CLI, "pick", "--compare", paths[0])
            )
            items += [left, second]
        return items

    # Nautilus 43 and older pass (window, files); Nautilus 44+ passes (files).
    def get_file_items(self, *args):
        return self._items(args[-1])
