# CompareCaracal

A cross-platform folder and file compare, merge and sync utility built in Rust
with [Slint](https://slint.dev/).

CompareCaracal is built on the Glowing Cat Software app template: it ships the
shared chrome and dialogs (About, startup Splash / donation nag, License Key,
and Settings) along with the licensing, theming, and packaging machinery. The
compare, diff, merge and sync logic lives in a UI-free `core` crate that the
GUI and the command-line tool share.

Version: 1.2.0

Platforms: Linux (x64, arm64), Windows (x64, arm64) and macOS (arm64).

## Features

- **Folder compare** — recursive, side by side, with a status for every item
  (same, different, left only, right only, type differs). Differing files show
  which side is newer. Folders collapse and expand and start closed.
  - **Two views**: Unified (one tree) or Side-by-Side (a left and a right
    list). Both use SVG toolbar buttons with tooltips.
  - **Choosing folders**: type or browse, drag a folder onto either side,
    step up one folder on either or both sides, swap the sides, or reopen a
    pair from File > Recents. Changing a path, the filter or the sides
    refreshes automatically. File > New opens another window.
  - **Compare by** size and modified time (fast, with a timestamp tolerance for
    FAT and network shares), BLAKE3 content hash, or byte for byte.
  - **Content checks in the background**: hash and byte-by-byte modes show the
    size and date result at once, then check the contents of same-size files
    with a progress bar and the current file name in the status bar. Rows
    read "Checking…" until settled, and the red X stops the check.
  - **Hash cache**: hash comparisons remember each file's hash in a small
    database in your per-user cache folder (never inside the folders you
    compare). A hash is reused only while the file's size, modified time and,
    on macOS and Linux, inode and change time are all unchanged, so repeat
    comparisons skip reading files that did not change. Settings can turn it
    off, clear it, or set how many hashes it keeps (500,000 by default).
  - **Quick refresh**: after a copy, move, rename or delete, only the items
    that changed are looked at again. Folders you did not touch are not
    rescanned, hashed or compared byte for byte.
  - **Named filters**: save sets of include/exclude patterns for files and
    folders (plus a "show hidden files" option) and switch between them from the
    funnel button in the toolbar. The active filter's name sits beside the
    funnel; Add… and Edit… open the editor.
  - **View filter**: toolbar buttons for all, differences, left only, right
    only and identical.
  - **Streaming and cancellable**: scanning and content checks run on worker
    threads with progress and a Cancel button (the Compare button turns into a
    red X while comparing).
- **File operations** — select items in either list (click, Shift-click,
  Ctrl/Cmd-click) and use the right-click menu: Set as Base, Set Both as Base,
  Copy to, Move to, Delete…, Rename…, Show in OS, Compare to the other side,
  and Compare to… (pick any two items). Holding a chosen modifier key while
  left-clicking opens the same menu (set in Settings for one-button mice).
  Copy and move skip files the other side already has with the same size and
  date, show progress with the current file name, and can be stopped with a
  red X; a stopped move never removes originals. Delete goes to the Trash by
  default. Several copies, moves and deletes can run at once, each with its
  own progress bar and red X; the status bar grows a row for each. An
  operation on items another one is already working on is refused, and none
  can start while a comparison is scanning (only one scan runs at a time).
  The app will not quit while an operation is running.
- **Text diff** — double-click a file to open a side-by-side diff with
  character-level highlights inside changed lines, synchronized scrolling, and
  Previous / Next Difference. Options to ignore leading/trailing or all
  whitespace and letter case.
- **Three-way merge** — File > Merge Three Files…: base + left + right (diff3 style), conflict navigation, take left / right / both / base, an editable merged output and save. Logic in `core/src/merge3.rs`.
- **Open With two items** — dropping or opening two files or two folders starts the compare at once; Linux `.desktop` (`%F`, `inode/directory`), Windows installer right-click verb and macOS document types are included.
- **Horizontal scrolling** in the text diff window, both panes together.
- **Merge** — copy a single difference left or right with the `»` / `«` buttons,
  then Save Left / Save Right. Undo is available, and closing a window with
  unsaved changes asks first. Line endings and the final newline of the
  destination are preserved. Files that are not valid UTF-8 open read-only so
  they cannot be damaged.
- **Synchronize** — mirror (either direction), update (copy new and newer
  files, never delete) or two-way. The Sync dialog shows every action first and
  lets you deselect items. Copies go through a temporary file and an atomic
  rename and keep the modified time and permissions. Folders created by a
  copy, move or sync get the source folder's modified time and (on macOS and
  Linux) its permissions; owner and group are not copied. Deleted items go to
  the Trash by default; folders are removed only when empty.
- **Command line** — the same engine without the window (see below).
- **Theming** that follows the OS accent color, with Light and Dark themes, a
  selectable font size and configurable highlight colors per theme.

## Command line

```bash
comparecaracal compare <left> <right> [--mode metadata|hash|bytes]
                       [--include GLOB]... [--exclude GLOB]... [--hidden]
                       [--exclude-file GLOB]... [--include-folder GLOB]...
                       [--exclude-folder GLOB]...
                       [--tolerance SECONDS] [--all] [--json] [--no-cache]
comparecaracal diff <left-file> <right-file> [--ignore-space exact|trim|all]
                       [--ignore-case] [--context N]
comparecaracal sync <left> <right> --sync mirror-ltr|mirror-rtl|update-ltr|update-rtl|two-way
                       [--dry-run] [--yes] [--permanent]
comparecaracal merge3 <base> <left> <right> [-o out]
                       [--on-conflict markers|left|right|both|base]
comparecaracal pick [--compare] <path>       comparecaracal pick --clear
comparecaracal quick-action install|uninstall    (macOS Finder Quick Action)
```

`merge3` exits 0 when the merge is clean, 1 when conflicts remain (written as
conflict markers) and 2 on error.

`--mode hash` remembers hashes between runs; `--no-cache` turns that off and
`comparecaracal clear-cache` forgets them. `COMPARECARACAL_CACHE_DB` moves the
database.

Exit status: `0` no differences, `1` differences found (or some sync actions
failed), `2` error. `sync` asks for confirmation unless `--yes` or `--dry-run`
is given, and refuses to change files when it has no terminal to ask on.

The GUI also accepts two paths: `comparecaracal-gui <left> <right>` compares two
folders or opens the diff for two files. On macOS, dropping two folders or two
files on the app icon (Dock or Finder) does the same.

## Right-click compare (file manager integration)

Select two files or two folders and compare them from the file manager.

- **macOS**: a Finder Quick Action, `Compare with CompareCaracal`. Install it
  from **File > Install Finder Quick Action…** (remove it with **File > Remove
  Finder Quick Action**), with `comparecaracal quick-action install`, or by
  running `packaging/macos/install-quick-action.sh`. It is copied to
  `~/Library/Services`; then right-click two selected items > **Quick Actions**.
  It runs `open -n -a CompareCaracal --args <a> <b>`, and shows a notification
  for any other number of items. The workflow lives in
  `packaging/macos/Compare with CompareCaracal.workflow` and is embedded in the
  app, so installing does not depend on how the app was packaged. A Quick Action
  was chosen over an `NSServices`/`NSMessage` entry in the app's own Info.plist
  because that needs a service provider object registered at run time inside
  the (signed) app, only works after Launch Services re-reads the bundle, and
  would need the app's code to change for every wording tweak; the workflow is
  plain files that survive re-signing.
- **Windows**: the installer's Explorer integration task adds **Select Left to
  Compare** and **Compare with Selected** for files and folders (Explorer
  sends one item per verb, so the first item is remembered in
  `%LOCALAPPDATA%\CompareCaracal\pick.txt`), next to Open With. On Windows 11
  they are under **Show more options**.
- **Linux**: `packaging/linux/install-linux.sh` installs actions for Nautilus
  (needs nautilus-python), Dolphin, Nemo and Thunar. With two items selected,
  **Compare with CompareCaracal** opens both; with one item selected,
  **Select Left to Compare** then **Compare with Selected** works across
  folders. `install-linux.sh --uninstall` removes them.

`comparecaracal pick <path>` remembers a left item; `comparecaracal pick
--compare <path>` compares it with `<path>` in the GUI (or remembers `<path>`
when nothing is remembered); `pick --clear` forgets it. The Windows and Linux
integrations have not been tried on those systems yet.

## Workspace layout

```
CompareCaracal/
├── Cargo.toml            # workspace (members: core, cli, gui, launch)
├── Cross.toml            # aarch64 Linux cross-build config
├── .cargo/config.toml    # static CRT on Windows
├── core/                 # compare / diff / merge / sync engine (no UI)
│   └── src/
│       ├── compare.rs     # folder comparison and result model
│       ├── scan.rs        # directory walker
│       ├── fileops.rs     # copy, move, delete and rename of selected items
│       ├── filter.rs      # include / exclude globs, hidden files
│       ├── hash.rs        # BLAKE3 hashing, byte comparison
│       ├── hashcache.rs   # SQLite cache of file hashes
│       ├── textdiff.rs    # side-by-side line diff + intra-line ranges
│       ├── merge.rs       # copy a difference, atomic text save
│       └── sync.rs        # plan builder + executor
├── cli/                  # `comparecaracal` command-line tool
├── gui/                  # the Slint desktop app
│   ├── build.rs          # compiles ui/app.slint; Windows icon/version resource
│   ├── app_icon.rc       # Windows icon resource script
│   ├── ui/app.slint      # main window, sync dialog, About/Splash/License/Settings
│   ├── ui/diff.slint     # side-by-side text diff window
│   ├── ui/theme.slint    # Theme global (incl. diff colors) + shared widgets
│   └── src/
│       ├── main.rs
│       ├── app.rs         # controller: compare, diff windows, sync, dialogs
│       ├── selection.rs   # list selection and the right-click menu
│       ├── filters.rs     # named filters
│       ├── colors.rs      # highlight color settings
│       ├── dnd.rs         # drag and drop of folders
│       ├── menu_macos.rs  # native macOS menu bar (muda)
│       ├── license.rs     # HMAC salt (git-ignored secret)
│       ├── license_mgr.rs # license validation + persisted Settings
│       ├── sys_colors.rs  # cross-platform OS accent/font-size reader
│       ├── macos_theme.rs / win_theme.rs / linux_theme.rs
│       └── resources/     # app_icon.png / .ico / .icns / _256.png
├── launch/               # macOS launcher shim (Open-With forwarding)
├── packaging/            # .desktop file, Windows installer (Inno Setup)
├── PLAN.md               # design notes and roadmap
└── .github/workflows/    # CI + multi-platform signed Release
```

## Building

```bash
cargo build --workspace
cargo run -p comparecaracal-gui
cargo run -p comparecaracal-cli -- compare <left> <right>
```

### Linux build dependencies

```bash
sudo apt-get install -y build-essential libfontconfig-dev \
  libx11-dev libxcursor-dev libxrandr-dev libxi-dev \
  libgl1-mesa-dev libxkbcommon-dev
```

## Testing

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Licensing

License keys are derived from the user's email with an HMAC:

```
key = HMAC-SHA256(LICENSE_SALT, email.lowercase().trim())
        -> hex, first 16 chars, uppercased, grouped XXXX-XXXX-XXXX-XXXX
```

The salt lives in `gui/src/license.rs`, which is **git-ignored** (a secret).
On a fresh clone / in CI, `gui/build.rs` regenerates it from the `LICENSE_SALT`
environment variable (or a placeholder, so the crate still compiles). The key
generator script, `generate_license_key.py`, is also git-ignored and kept local.

Settings (including the saved license, theme, font size, default compare mode,
named filters, hidden-file, Trash and hash-cache options, highlight colors, and
recent comparisons) persist to
`~/.config/glowingcat/comparecaracal-settings.json`.

## Packaging

- **macOS**: GlowingCatRustKit's `packaging/macos_bundle.sh <target> <out-dir>`
  (run from this repository's root) builds a signed `.app` + `.dmg` (arm64)
  from `[package.metadata.glowingcat]` in `gui/Cargo.toml`. The command-line
  tool is inside the app at `Contents/Resources/bin/comparecaracal`.
- **Windows**: `packaging/windows/comparecaracal.iss` (Inno Setup) builds an
  installer that includes the command-line tool, with an optional PATH entry.
- **Linux**: `cargo deb` / `cargo generate-rpm` using the metadata in
  `gui/Cargo.toml`. Both packages install `comparecaracal` and
  `comparecaracal-gui`.

The GitHub `Release` workflow (GlowingCatRustKit's shared release workflow)
builds, signs, and publishes all of the above. Run it with a version, or tick
"Dry run" to build and package without committing, tagging or publishing.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
