<div style="float: left;margin-right:10pt;">

![](assets/app_icon_256.png){width=256}

</div>

# CompareCaracal User Guide

**Version 1.2.0**

CompareCaracal is a cross-platform folder and file compare, merge and synchronize utility for macOS, Windows and Linux. Compare two folders side by side, see at a glance what is the same, different or missing, open a line-by-line diff of any text file, copy individual differences from one side to the other, and synchronize two folders with a preview of every action before anything changes. The same engine is also available as a command-line tool.

---

<div style="clear: left;">

## Table of Contents

- [Getting Started](#getting-started)
- [The Main Window](#the-main-window)
- [Menus](#menus)
- [Features](#features)
  - [Choosing the Folders to Compare](#choosing-the-folders-to-compare)
  - [Compare Methods](#compare-methods)
  - [Reading the Results](#reading-the-results)
  - [Filtering What Is Compared](#filtering-what-is-compared)
  - [Selecting Items and the Item Menu](#selecting-items-and-the-item-menu)
  - [Copy, Move, Delete and Rename](#copy-move-delete-and-rename)
  - [The Text Diff Window](#the-text-diff-window)
  - [Merging Differences](#merging-differences)
  - [Synchronize](#synchronize)
  - [The Hash Cache](#the-hash-cache)
  - [Settings](#settings)
  - [The Command-Line Tool](#the-command-line-tool)
- [AI Assistant](#ai-assistant)
- [File Locations](#file-locations)
- [Platform Support](#platform-support)
- [Troubleshooting](#troubleshooting)
- [License Key](#license-key)
- [License](#license)

---

## Getting Started

1. Start CompareCaracal. The main window opens with two empty folder fields.
2. Type a folder path into **Left folder** and another into **Right folder**, or click **Browse…** next to each field, or drag a folder from Finder, Explorer or your file manager onto the left or right half of the window.
3. Click the **Compare** button in the toolbar (or choose **File > Compare**). The results list fills in, one row per file or folder.
4. Double-click a file to see a line-by-line diff. Right-click an item to copy, move, delete, rename or reveal it. Click the **Synchronize…** button to make the two folders match.

To try the program with sample data, compare two copies of a folder of text files in which some files have been edited, added or removed. For the screenshots in this guide, the left folder was a set of public-domain books organized in folders (`archive`, `drama`, `essays`, `fiction`, `history`, `images`, `misc`, `philosophy`, `poetry`, `reference`, `science`) and the right folder was a second copy with several files edited, a few files removed, and extra files added (an extra `drafts` folder and a `right_only` folder).

![Main window after comparing two folders (Unified view, all items shown)](assets/main_window.png)


### Opening Folders or Files from the Command Line

You can start the program with two paths: `comparecaracal-gui <left> <right>`. Two folders are compared immediately; two files open the text diff window. On macOS you can also use Open With (the launcher forwards the paths to the running app).

**Dropping or opening two items.** Dropping two files or two folders on the app icon, on the window, or opening them with the OS **Open With CompareCaracal** command starts the compare at once. Select two files (or two folders) in the file manager, then choose **Open With > CompareCaracal** (Finder, Linux file managers) or **Open With CompareCaracal** in the Explorer right-click menu (offered by the Windows installer as an optional task). Items that the system delivers one at a time are collected for a fraction of a second and compared together.

---

## The Main Window

From top to bottom the main window contains the toolbar, the folder fields, the results list, the status bar, and a number of dialogs that appear on top of it.

### The Toolbar

Every toolbar button is an icon with a tooltip. From left to right:

| Button | What it does |
|--------|--------------|
| **Settings** (gear) | Opens the [Settings](#settings) dialog. |
| **Unified view** | Shows one tree of all items with the left and right information on each row. |
| **Side-by-Side view** | Shows a left list and a right list next to each other. |
| **Compare by size and modified time** | Fast compare. Selects the "Size and time" method. |
| **Compare by content hash** | Compares file contents using a BLAKE3 hash. |
| **Compare byte by byte** | Compares file contents byte for byte. |
| **Show all items** | View filter: every item. |
| **Show differences** | View filter: only items that differ (different, left only, right only, type differs, errors). |
| **Show items only on the left** | View filter: items that exist only on the left. |
| **Show items only on the right** | View filter: items that exist only on the right. |
| **Show identical items** | View filter: items that are the same on both sides. |
| **Filter** (funnel) | Opens the menu of named filters, with **Add…** and **Edit…**. The name of the active filter is displayed beside the funnel. |
| **Compare** | Runs the comparison. While a comparison is running, the button becomes a red **X** labeled "Cancel the comparison". |
| **Synchronize…** | Opens the [Synchronize](#synchronize) dialog for the current comparison. |

The selected compare method and the selected view are shown as pressed buttons.

![Toolbar](assets/toolbar.png)


### The Folder Fields

Below the toolbar are two rows of controls:

- **Left folder** and **Right folder** text fields. Type or paste a path. Changing a path, the compare method, the filter or the view refreshes the comparison automatically once a comparison has been made.
- **Browse…** buttons open the system folder chooser for each side.
- **Left side: go up one folder**, **Right side: go up one folder** and **Both sides: go up one folder** buttons move the root of the comparison to the parent folder. Use them when you started too deep.
- **Swap left and right** exchanges the two paths.

A folder dragged onto the window sets the left side if it is dropped on the left half of the window, and the right side if dropped on the right half. If two folders are dropped together, they fill the left side first and then the right side, regardless of where they were dropped. While you drag, a banner reads "Drop to set the left side" or "Drop to set the right side".

### The Results List

In **Unified** view each row shows:

| Column | Meaning |
|--------|---------|
| **Name** | The file or folder name, indented to show its depth. Folders end in `/` and have a `>` (collapsed) or `v` (expanded) arrow. |
| **Left size** | Size of the file on the left side. |
| **Left modified** | Last modified date and time on the left. |
| **Status** | Same, Different, Left only, Right only, Type differs, Error, or Checking…. |
| **Right size** | Size of the file on the right side. |
| **Right modified** | Last modified date and time on the right. |

In **Side-by-Side** view the left and right lists each show **Name**, **Size** and **Modified** for their own side. Rows line up across the two lists.

Status colors follow the highlight colors of the current theme (see [Settings](#settings)).

Folders start closed after a comparison. Click the arrow, or double-click a folder row, to open or close it. Folders you have opened stay open when the list is refreshed after a copy, move, rename or delete.

When the list has nothing to show, the window displays either "Choose two folders and press Compare." (nothing compared yet) or "Nothing to show in this view. Change the Show or filter buttons to see more."

![Side-by-Side view with the folders collapsed](assets/side_by_side_view.png)


### The Status Bar

The bottom of the window shows:

- A **summary** of the comparison (counts of items by status) at the right side.
- Messages such as "Only files can be compared in detail."
- A **progress row** during scanning, and a second row ("Checking the contents of N files…") while hash or byte-by-byte checks run in the background, with the current file name and a red **X** to stop.
- One **row per running copy, move or delete operation**, each with its own progress bar and red **X**. When several operations run at once, the status bar grows one row for each.

![Status bar with running operations – suggested file: assets/status_bar_operations.png](assets/status_bar_operations.png)

*Sample data: copy a large folder (for example `/Users/Shared/Gutenberg` or a folder on `/Volumes/Public`) to the other side so a progress bar shows, and start a hash comparison at the same time.*

---

## Menus

CompareCaracal uses a native application menu bar. On macOS it lives in the system menu bar at the top of the screen, and the first menu is named **CompareCaracal**. On Windows and Linux the menu bar is part of the window, and the first menu is also named **CompareCaracal**.

### CompareCaracal Menu

| Item | Shortcut (macOS) | What it does |
|------|------------------|--------------|
| **About CompareCaracal** | | Shows the About dialog: name, version, copyright, a link to Glowing Cat Software and to the GitHub issue tracker, and whether the app is licensed. |
| **Settings…** | ⌘, | Opens the Settings dialog. |
| Services, Hide CompareCaracal, Hide Others, Show All (macOS only) | system | Standard macOS items. |
| **Quit CompareCaracal** | ⌘Q | Quits. The program will not quit while a copy, move or delete is running; it shows a "Still working" notice instead. (On Windows and Linux this item is named **Quit**.) |

### File Menu

| Item | Shortcut (macOS) | What it does |
|------|------------------|--------------|
| **New** | ⌘N | Opens another CompareCaracal window. A window opened this way does not show the donation splash at startup. |
| **Compare** | ⌘R | Runs the comparison for the current folders (same as the toolbar button). |
| **Synchronize…** | ⇧⌘S | Opens the Synchronize dialog. |
| **Recents** | | A submenu listing recent comparisons, newest first (up to 20). Choose one to reopen that pair of folders and compare them. **Clear Recents** empties the list. When the list is empty the submenu shows "No Recent Comparisons". |
| **Close Window** | ⌘W | Closes the window. |

### Edit Menu

| Item | Shortcut (macOS) | What it does |
|------|------------------|--------------|
| Undo, Redo (macOS only) | ⌘Z, ⇧⌘Z | Standard macOS items. |
| **Cut** | ⌘X | Cuts selected text in a text field. |
| **Copy** | ⌘C | Copies selected text. |
| **Paste** | ⌘V | Pastes text, for example into a folder field. |
| **Select All** | ⌘A | Selects all text in the active field. |

### Help Menu

| Item | What it does |
|------|--------------|
| **License Key…** | Opens the License Key dialog. See [License Key](#license-key). |

On Windows and Linux the menu bar items are the same, but they have no keyboard accelerators assigned by CompareCaracal (the shortcuts above are those of the macOS menu). On those systems the application menu contains **About CompareCaracal**, **Settings…** and **Quit**, and **Close Window** in the File menu closes the window.

![The File menu – suggested file: assets/file_menu.png](assets/file_menu.png)

*Sample data: have at least two previous comparisons in Recents so the Recents submenu is populated. Open File > Recents.*

---

## Features

### Choosing the Folders to Compare

You can set the folders in five ways:

1. Type or paste a path into **Left folder** and **Right folder**.
2. Click **Browse…** beside a field.
3. Drag a folder onto the window (left half sets the left side, right half sets the right side).
4. Use **File > Recents** to reopen a pair you compared earlier. Only comparisons you start yourself are added to Recents; comparisons opened from the command line or refreshed after a synchronize are not.
5. Start the app with two paths on the command line.

Use the **up one folder** buttons and **Swap left and right** to adjust the roots. **Set as Base** and **Set Both as Base** in the item menu (below) make the selected subfolder the new root of the comparison, which is useful for focusing on one part of a large tree.

### Compare Methods

| Method (Settings name) | Toolbar button | How two files are judged the same |
|------------------------|----------------|-----------------------------------|
| **Size and time** | Compare by size and modified time | Same size and modified times within a tolerance of 2 seconds. Fast. The tolerance allows for FAT file systems and network shares that store times with coarse precision. |
| **Content hash** | Compare by content hash | Same size and the same BLAKE3 hash of the contents. |
| **Byte by byte** | Compare byte by byte | Same size and identical contents, compared directly. |

The method that is used when CompareCaracal starts is set in [Settings](#settings) (**Default Compare**). Changing the toolbar button changes the method for the current window.

In the hash and byte-by-byte methods the quick size and date result appears first. CompareCaracal then checks the contents of files that have the same size, in the background. Until a row has been settled it shows **Checking…** in the Status column. The status bar shows progress and the name of the file being checked. You can keep working while this happens. Click the red **X** to stop the content checks; rows that have not been checked keep their quick result.

When you press Compare with a content method, a notice titled "Content comparison can take longer" explains this. The notice can be switched off in Settings (**Warn before hash and byte-by-byte comparisons**).

For files that differ, the list shows which side is newer.

### Reading the Results

| Status | Meaning |
|--------|---------|
| **Same** | The item matches on both sides under the chosen method. |
| **Different** | The item exists on both sides but differs. |
| **Left only** | Exists only in the left folder. |
| **Right only** | Exists only in the right folder. |
| **Type differs** | One side is a file and the other is a folder, for example. |
| **Error** | The item could not be read (for example, permission denied). |
| **Checking…** | A content check is still running for this item. |

Use the view filter buttons (**Show all items**, **Show differences**, **Show items only on the left**, **Show items only on the right**, **Show identical items**) to restrict the list. A folder is shown if it contains any matching item.

### Filtering What Is Compared

Named filters decide which files and folders take part in a comparison at all. Click the funnel button to open the filter menu and choose a filter. The active filter's name is displayed next to the funnel. Choose **Add…** to create a filter or **Edit…** to change the active one.

The filter editor has these fields:

- **Name**: the filter's name ("Filter name").
- **Include files**, **Exclude files**, **Include folders**, **Exclude folders**: one pattern per line. A name without a slash matches at any depth. `*` and `?` are wildcards.
- **Show hidden files**: includes names that start with a dot (hidden files are skipped by default).

Buttons: **Clear** (empties the patterns), **Delete…** (only for a saved filter; asks "Delete this filter?" with **Keep** and **Delete**), **Cancel** and **Save**.

Examples:

| Goal | Setting |
|------|---------|
| Compare only text files | Include files: `*.txt` |
| Ignore build output | Exclude folders: `target`, `node_modules` |
| Skip backup files | Exclude files: `*~` and `*.bak` |

Filters are saved in your settings file and persist between sessions.

![Filter editor with an include and an exclude pattern](assets/filter_editor.png)


### Selecting Items and the Item Menu

Click a row to select it. Shift-click selects a range. Ctrl-click (Cmd-click on macOS) adds or removes a single row. In Side-by-Side view each list has its own selection.

Right-click a selected item to open the **item menu**. For a one-button mouse or trackpad, choose a modifier key under **Item menu click** in Settings. A left click while holding that key then opens the same menu. (The choices are None, Control, Option/Alt and Command/Windows depending on the system; the key you pick no longer extends the selection.)

| Item | When it is available |
|------|----------------------|
| **Set as Base** | One folder selected. The folder becomes the root on that side. |
| **Set Both as Base** | One folder that exists on both sides. Both roots move into it. |
| **Copy to Right / Copy to Left** | Any selection. The direction depends on the list you clicked in. |
| **Move to Right / Move to Left** | Any selection. |
| **Delete…** | Any selection. |
| **Rename…** | One item. |
| **Show in OS** | One item. Opens Finder or Explorer with the item selected. On Linux the containing folder opens in the file manager. |
| **Compare to Right / Compare to Left** | One item that exists on both sides with the same type. Opens the text diff (for files) or a new comparison (for folders). |
| **Compare to…** | One item. Starts a "pick" mode: a banner asks you to choose any second item, and a **Cancel** button leaves it. Use it to compare two items with different names. |

![The item (right-click) menu – suggested file: assets/item_menu.png](assets/item_menu.png)

*Sample data: select a file such as `fiction/adventure/...` in the left list of the sample pair and right-click it.*

### Copy, Move, Delete and Rename

**Copy to / Move to.** The selected items are copied (or moved) to the same relative place on the other side. Files that the other side already has with the same size and date are skipped. If files would be overwritten, a dialog titled "Replace existing files?" says how many files will be replaced, with the button **Copy and Replace** or **Move and Replace**. Each operation shows a progress bar with the current file name and a red **X**. Clicking the X asks "Stop copying?" or "Stop moving?" with **Stop** and **Keep going**. A stopped move never deletes originals. Copied folders get the source folder's modified time and, on macOS and Linux, its permissions (owner and group are not copied).

**Delete…** Asks "Delete this item?" (or "Delete N items?") and lists up to five names ("…and N more"). With the Trash option on (default), the button reads **Move to Trash** and the items go to the system Trash. With the Trash option off the button reads **Delete** and the message says the deletion is permanent and cannot be undone.

**Rename…** Opens a Rename dialog with the current name. Enter the new name and click **Rename**. Errors (such as a name that already exists) appear in red under the field.

**Several operations at once.** You can start further copies, moves or deletes while others are running. Each gets its own status row. An operation that involves items another operation is already working on is refused. No operation can start while a comparison is scanning, because only one scan runs at a time. CompareCaracal will not quit while an operation is running.

**Quick refresh.** After an operation only the items that changed are looked at again. Folders you did not touch are not rescanned, rehashed or compared byte for byte.

### The Text Diff Window

Double-click a file row (or choose **Compare to Left/Right** or **Compare to…** from the item menu) to open the diff window for that file. Each diff opens in its own window.

The window title shows the two file names. The top bar contains:

| Control | Purpose |
|---------|---------|
| **Previous Difference** / **Next Difference** | Jump to the previous or next block of changes. Disabled when there are none. |
| **Whitespace** | **Exact**, **Ignore leading/trailing**, or **Ignore all** whitespace differences. |
| **Ignore case** | Treat upper and lower case letters as equal. |
| **Undo** | Reverses the last merge step. |
| **Save Left** / **Save Right** | Writes the edited text for that side. Enabled only when that side has unsaved changes. |

Two panes show the left file and the right file with line numbers. Added, removed and changed lines are colored, and inside a changed line the individual characters that differ are highlighted using the **Changed text** color. The two panes scroll together. When a line is wider than a pane, a horizontal scroll bar appears under the panes; it scrolls both panes at once (a sideways trackpad or wheel gesture works too), and the line numbers stay in place. The status text under the panes describes the current state.

Limits and safeguards:

- Files larger than 50 MB are not shown as text.
- A file that looks binary is not opened ("looks like a binary file").
- A file that is not valid UTF-8 opens **read-only**, with the message "Not valid UTF-8: shown read-only so the file cannot be damaged."
- If only one side has the file, the other side is shown empty.

![Text diff window with changed lines highlighted](assets/diff_window.png)


### Merging Differences

In the middle gutter of each difference block there are two arrow buttons:

- **»** copies that block from the left file to the right file.
- **«** copies that block from the right file to the left file.

Each merge changes the in-memory text of one side only. Use **Undo** to step back. Then click **Save Left** and/or **Save Right** to write the files. Saving writes through a temporary file and an atomic rename, preserves the file's line endings, and keeps the destination's final newline setting. If you close a diff window that has unsaved changes, a dialog titled "Discard unsaved changes?" with the text "This window has changes that have not been saved." offers **Keep Editing** and **Discard**.

After saving, the main window's comparison picks up the new state of the file.

![Merging a difference – suggested file: assets/merge_diff.png](assets/merge_diff.png)

*Sample data: the same diff as above, after clicking » on one block so that Save Right is enabled and Undo is active.*

### Merging Three Files

Choose **File > Merge Three Files…**. The left and right files come from the main window's paths when both are files; otherwise you are asked for them. You are then asked for the **base**, the common ancestor of both. The merge window lists every change; conflicts (both sides changed the same lines differently) are marked until you decide them.

- **Previous Conflict** / **Next Conflict** move through the conflicts and scroll the output to them.
- **Take Left**, **Take Right**, **Take Both** (left then right) and **Take Base** decide the selected change. Changes made on one side only, or identically on both, are applied automatically.
- The **Merged output** pane is editable. After a manual edit the Take buttons are off, because they would replace your edit; **Discard Manual Edits** returns to the Take choices.
- **Save Merged…** writes the output. It refuses while conflicts remain unresolved, unless you edited the output by hand. Unresolved conflicts appear in the output between `<<<<<<< left`, `||||||| base`, `=======` and `>>>>>>> right` lines.

### Synchronize

Click **Synchronize…** (or **File > Synchronize…**) after a comparison. The dialog titled **Synchronize** has a **Mode** menu with five choices:

| Mode | Effect |
|------|--------|
| **Mirror left to right** | The right folder becomes a copy of the left. Items only on the right are deleted. |
| **Mirror right to left** | The left folder becomes a copy of the right. Items only on the left are deleted. |
| **Update right from left** | Copies new and newer items to the right. Never deletes. |
| **Update left from right** | Copies new and newer items to the left. Never deletes. |
| **Two-way** | Copies new and newer items in both directions. Never deletes. When both sides changed and neither is newer, the file is skipped as a conflict. |

Below the mode is the **plan**: a list with one line per action and a checkbox at its left.

- `Copy left → right   name   (size)` and `Copy right → left   name   (size)`
- `Create folder on left/right   name`
- `Delete from left/right   name` (deletions are shown in red)
- `Skip   name   (reason)`, for example "conflict: contents differ, no newer side". Skipped items cannot be selected.

Untick any action you do not want. A summary line under the list states the number of copies, folders, deletions and the total bytes. If there is nothing to do, the list reads "Nothing to do." Changing the mode rebuilds the plan.

Click **Synchronize** to run the selected actions. Progress is shown in the dialog. The button next to it reads **Cancel** before the run and **Stop** during it. Copies go through a temporary file and an atomic rename, and keep the modified time and permissions. Deleted items go to the Trash when the Trash option is on, and folders are removed only when they are empty. When the synchronization finishes, the comparison is refreshed.

For safety, review the plan before pressing Synchronize, especially in a mirror mode.

![Synchronize dialog showing the planned operations](assets/sync_dialog.png)


### The Hash Cache

Hash comparisons remember each file's hash in a small SQLite database in your per-user cache folder (never inside the folders you compare). A stored hash is reused only while the file's size and modified time are unchanged and, on macOS and Linux, its inode and change time are unchanged too. Repeated comparisons therefore skip reading files that did not change.

In [Settings](#settings) you can turn the cache off, clear it with **Clear hash cache**, and set how many hashes it keeps (**Hashes to remember**, 500,000 by default; the least recently used are dropped beyond that; each entry takes roughly half a kilobyte). A line in Settings shows information about the current cache.

### Settings

Open **Settings** from the toolbar gear, from the CompareCaracal menu (**Settings…**, ⌘, on macOS).

| Setting | Choices / meaning |
|---------|-------------------|
| **Theme** | **Light** or **Dark**. The default for a new settings file is Dark. |
| **Font Size** | **System** (follow the operating system), **Small**, **Medium**, **Large**. |
| **Default Compare** | **Size and time**, **Content hash**, **Byte by byte**. Used when a window starts. |
| **Move deleted files to the Trash** | On by default. When off, deletes are permanent. |
| **Item menu click** | A modifier key that, held with a left click, opens the item menu (for one-button mice). The choices are None, Control, Option, Command on macOS and None, Control, Alt, Windows elsewhere. |
| **Warn before hash and byte-by-byte comparisons** | Shows the "can take longer" notice. |
| **Remember file hashes between comparisons** | Turns the hash cache on or off. |
| **Clear hash cache** | Deletes all remembered hashes. |
| **Hashes to remember** | Maximum number of hashes in the cache. |
| **Highlight colors** (for the current theme) | Colors for **Different**, **Left only**, **Right only**, **Type differs**, **Error**, **Changed text** and **Highlight**. Each theme (Light and Dark) has its own set. Pick from a palette or type a hex color such as `#E3B341`. **Reset colors** restores the defaults. |

Click **Save** to apply or **Cancel** to discard. Invalid values are reported in red at the bottom of the dialog. The theme follows the operating system's accent color where the system provides one.

![Settings dialog – suggested file: assets/settings_dialog.png](assets/settings_dialog.png)

*Sample data: open Settings with the Dark theme and scroll so the highlight colors are visible.*

### Comparing from the File Manager

You can compare two items without opening CompareCaracal first.

**macOS:** choose **File > Install Finder Quick Action…** once. Then select two files or two folders in Finder, right-click, and choose **Quick Actions > Compare with CompareCaracal**. If the action is not listed, enable it in System Settings > Privacy & Security > Extensions > Finder. **File > Remove Finder Quick Action** takes it away. Any selection other than two items shows a notification.

**Windows:** the installer's Explorer option adds **Select Left to Compare** and **Compare with Selected** to the right-click menu of files and folders (under **Show more options** on Windows 11). Right-click the first item and choose Select Left to Compare, then right-click the second and choose Compare with Selected.

**Linux:** run `packaging/linux/install-linux.sh` from the source tree. Nautilus (with nautilus-python), Dolphin, Nemo and Thunar then offer **Compare with CompareCaracal** when two items are selected, and **Select Left to Compare** / **Compare with Selected** for one item at a time.

The same two-step selection is available from a terminal: `comparecaracal pick <path>` remembers the left item, and `comparecaracal pick --compare <path>` opens the comparison.

### The Command-Line Tool

The `comparecaracal` tool uses the same engine as the window, without a GUI. Use it in scripts and scheduled jobs.

```
comparecaracal compare <left> <right> [--mode metadata|hash|bytes]
                       [--include GLOB]... [--exclude GLOB]... [--hidden]
                       [--exclude-file GLOB]... [--include-folder GLOB]...
                       [--exclude-folder GLOB]...
                       [--tolerance SECONDS] [--follow-symlinks]
                       [--all] [--json] [--no-cache]
comparecaracal diff <left-file> <right-file> [--ignore-space exact|trim|all]
                       [--ignore-case] [--context N]
comparecaracal sync <left> <right>
                       --sync mirror-ltr|mirror-rtl|update-ltr|update-rtl|two-way
                       [same options as compare]
                       [--dry-run] [--yes] [--permanent]
comparecaracal merge3 <base> <left> <right> [-o out]
                       [--on-conflict markers|left|right|both|base]
comparecaracal pick [--compare] <path>
comparecaracal pick --clear
comparecaracal quick-action install|uninstall
comparecaracal clear-cache
```

| Option | Meaning |
|--------|---------|
| `--mode` | `metadata` (default, size and modified time), `hash` (BLAKE3) or `bytes`. |
| `--include GLOB` | Only compare files matching the pattern. Repeatable. |
| `--exclude GLOB` | Skip files and folders matching the pattern. Repeatable. |
| `--exclude-file GLOB` | Skip only files. |
| `--include-folder GLOB` | Only compare files inside matching folders. |
| `--exclude-folder GLOB` | Skip matching folders and their contents. |
| `--hidden` | Include names that start with a dot. |
| `--tolerance SECONDS` | Modified times closer than this count as equal (default 2). Must not be negative. |
| `--follow-symlinks` | Follow symbolic links instead of comparing the link itself. |
| `--no-cache` | Do not read or write the hash cache (hash mode only). |
| `--all` | (compare) Also list identical entries. |
| `--json` | (compare) Print JSON instead of text. |
| `--ignore-space` | (diff) `exact` (default), `trim` or `all`. |
| `--ignore-case` | (diff) Ignore letter case. |
| `--context N` | (diff) Lines of unchanged context around each difference (default 3). |
| `--sync MODE` | (sync) The mode, matching the five GUI modes. |
| `--dry-run` | (sync) Show the plan and exit without changing anything. |
| `--yes`, `-y` | (sync) Do not ask for confirmation. |
| `--permanent` | (sync) Delete permanently instead of using the trash. |

`comparecaracal clear-cache` forgets every remembered hash. The environment variable `COMPARECARACAL_CACHE_DB` moves the cache database.

**Exit status:** `0` no differences, `1` differences found (or some sync actions failed), `2` error.

`sync` asks for confirmation before changing anything unless `--yes` or `--dry-run` is given, and it refuses to change files when it has no terminal to ask on.

**Where the tool is installed.**

| System | Location |
|--------|----------|
| macOS | Inside the app: `CompareCaracal.app/Contents/Resources/bin/comparecaracal`. Add that folder to your `PATH` or call it by full path. |
| Windows | The installer includes it and has an optional PATH entry. |
| Linux | The `.deb` and `.rpm` packages install both `comparecaracal` and `comparecaracal-gui`. |

Examples:

```bash
# List differences by content hash
comparecaracal compare ~/Projects/site ~/Backup/site --mode hash

# Only text files, skip build output, JSON output
comparecaracal compare a b --include '*.txt' --exclude-folder target --json

# Preview a mirror
comparecaracal sync a b --sync mirror-ltr --dry-run

# Line diff with 5 lines of context, ignoring whitespace and case
comparecaracal diff old.txt new.txt --ignore-space all --ignore-case --context 5
```

![Command-line compare output – suggested file: assets/cli_compare.png](assets/cli_compare.png)

*Sample data: run `comparecaracal compare test1 test2` and then `comparecaracal sync test1 test2 --sync mirror-ltr --dry-run` in a terminal window.*

---

## AI Assistant

CompareCaracal has no AI features, so this guide has no AI Assistant section.

---

## File Locations

| File | Location | Purpose |
|------|----------|---------|
| Settings | `~/.config/glowingcat/comparecaracal-settings.json` (Windows: `.config\glowingcat\comparecaracal-settings.json` in your user folder) | Theme, font size, default compare method, view mode, Trash and hash-cache options, named filters, highlight colors, recent comparisons and the saved license. |
| Hash cache | `glowingcat/comparecaracal-hashes.sqlite3` inside your per-user cache folder (for example `~/Library/Caches` on macOS, `~/.cache` on Linux, `%LOCALAPPDATA%` on Windows) | Remembered file hashes. Override with the `COMPARECARACAL_CACHE_DB` environment variable. |
| Command-line tool (macOS) | `CompareCaracal.app/Contents/Resources/bin/comparecaracal` | The `comparecaracal` tool. |

Deleting the settings file resets all settings, including the saved license, filters and recents. The hash cache can be removed at any time with **Clear hash cache** or `comparecaracal clear-cache`; it will be rebuilt as needed.

---

## Platform Support

| Platform | Status |
|----------|--------|
| macOS (Apple Silicon ARM64) | Full support |
| Windows (x64 and ARM64) | Full support |
| Linux (x64 and ARM64) | Full support |

CompareCaracal is written in Rust and uses the Slint user interface toolkit. The compare, diff, merge and sync engine is a separate library shared by the window and the command-line tool.

### Platform-Specific Notes

**macOS:**
- The menu bar is in the system menu bar. About, Settings and Quit are in the **CompareCaracal** menu, and License Key is in the **Help** menu.
- Menu shortcuts use the Command key (⌘). Item menu click choices are named Control, Option and Command.
- Trash means the Finder Trash. **Show in OS** reveals the item in Finder.

**Windows:**
- The menu bar is in the window. Trash means the Recycle Bin. **Show in OS** opens Explorer with the item selected.
- The Item menu click choices are named Control, Alt and Windows.

**Linux:**
- The menu bar is in the window. Trash uses the desktop's trash. **Show in OS** opens the containing folder in your file manager (it cannot select the item).
- Building from source needs the packages listed in the project's README (fontconfig, X11, xkbcommon and OpenGL development libraries).

---

## Troubleshooting

| Problem | What to do |
|---------|-----------|
| Nothing happens when I press Compare | Both folder fields need valid folder paths. The list says "Choose two folders and press Compare." until a comparison has run. |
| The list looks empty after comparing | A view filter button (for example **Show differences**) or a named filter is hiding items. Click **Show all items** and check the funnel menu. |
| Files that look identical show as Different | In Size and time mode, the modified times differ by more than 2 seconds. Use **Content hash** or **Byte by byte** to compare the contents. |
| Hash or byte-by-byte comparison is slow | Every file with the same size on both sides is read. The hash cache makes repeat hash comparisons fast. Make sure **Remember file hashes between comparisons** is on. |
| Rows keep saying "Checking…" | Content checks are still running. Wait for the status-bar progress to finish, or click the red X to stop and keep the quick result. |
| A hidden file or folder is missing | Hidden names (starting with a dot) are skipped. Open the filter editor and tick **Show hidden files**. |
| A file will not open in the diff window | It is over 50 MB, or it looks like a binary file. Files that are not valid UTF-8 open read-only. |
| Save Left or Save Right is gray | Only a side that has unsaved merge changes can be saved. |
| I cannot start a copy, move or delete | A comparison is still scanning, or another operation is already using the same items. Wait for it or stop it with its red X. |
| The app will not quit | A copy, move or delete is running. Wait for it to finish or stop it. |
| Delete was permanent | **Move deleted files to the Trash** is off in Settings (or `--permanent` was used on the command line). |
| Sync from the command line stops with a message about confirmation | `sync` needs a terminal to ask on. Add `--yes` (or `--dry-run`) when running from scripts. |
| Pasting into a field does nothing on macOS | Use **Edit > Paste** or ⌘V. CompareCaracal provides its own Edit menu items for its text fields. |

For license problems, see the troubleshooting table in [License Key](#license-key).

---

### Feature Requests and Bug Reporting

You may report issues and request new features using our [GitHub issue tracker](https://github.com/richlesh/CompareCaracal/issues).

---

## License Key

CompareCaracal is free and open source software (GNU General Public License v3.0). A license key is optional. It supports the continued development of the software, and entering one removes the registration reminders: the splash screen shown when the app starts and the reminder that appears periodically (every 5th time you press **Compare** or **Synchronize**) while the app is unlicensed.

### How to Obtain a License Key

1. Open the purchase page in your web browser. You can reach it from the **License Key** dialog (click the link **Donate at Glowing Cat Software to get a license key.**) or from the **Donate at Glowing Cat Software** link in the About dialog and the startup splash.
2. Complete the purchase using **the email address you want the key tied to**. The key is generated from that address, so use one you can still find later.
3. Keep the license key you receive and the email address you used. Together they are your license.

The key is **16 characters** (letters and digits), usually written in four groups of four: `XXXX-XXXX-XXXX-XXXX`.

### Entering Your License Key

1. Open the **License Key** dialog with **Help > License Key…**.
2. Type or paste the **email address** you used for the purchase into the first field (**Your email address**).
3. Type or paste the **16-character license key** into the second field (**XXXX-XXXX-XXXX-XXXX**). You can paste it with or without dashes, in upper or lower case. The dialog adds the dashes and capital letters for you.
4. When the email and key match, the **Save** button becomes active. Click **Save**.
5. The dialog closes. The registration reminder is gone from now on, and **About** shows that the app is licensed (it displays "Thank you for donating to Glowing Cat Software!").

![License Key dialog – suggested file: assets/LicenseKeyDialog.png](assets/LicenseKeyDialog.png)

*Setup: open Help > License Key… with the fields empty, or with a clearly fake email and key. Never show a real key.*

Use **Cancel** to close the dialog without saving. The email address is not case-sensitive and extra spaces before or after it are ignored. Your license key is checked on your own computer, so no internet connection is needed to enter it.

### Where Your License Is Stored

Your email address and license key are saved in the app's settings file, in a folder named `glowingcat` inside the `.config` folder of your home folder:

| System | Location |
|--------|----------|
| macOS and Linux | `~/.config/glowingcat/comparecaracal-settings.json` |
| Windows | `.config\glowingcat\comparecaracal-settings.json` in your user folder (`C:\Users\<you>`) |

The key is remembered between sessions. To move a license to another computer, enter the same email and key there. To remove a license from this computer, delete the license entries from the settings file while the app is closed (or delete the settings file, which also resets your other settings).

### Troubleshooting the License Dialog

| Problem | What to do |
|---------|-----------|
| **Save** stays gray | The email and key do not match. Check that the email is exactly the address used for the purchase (watch for typos and for a different address than the one you expected), and that the key has 16 characters. |
| Pasted key looks different | That is normal: the dialog removes characters that are not letters or digits, makes letters uppercase, and adds a dash after every fourth character. |
| The reminder still appears after saving | Close and reopen the app, then open **About** to confirm it says the app is licensed. Re-enter the email and key if it does not. |
| The license is gone after reinstalling or on a new computer | Settings live in your home folder, not in the app. Enter the same email and key again. |
| You cannot find your key | Search your mailbox for the purchase receipt. If it is not there, contact Glowing Cat Software at [glowingcatsoftware.com](https://glowingcatsoftware.com) or through the app's GitHub issue tracker. |

### Why Support Open Source?

CompareCaracal is released under the GNU General Public License v3.0, which means it is free to use, study, modify, and share. Open source software like this is often maintained by small teams or individuals who rely on community support to keep improving it.

Purchasing a license key, even though the software is free, directly funds:

- **Ongoing development**: new features, platform support, and other enhancements
- **Bug fixes and maintenance**: keeping the app stable across macOS, Windows, and Linux
- **Long-term sustainability**: ensuring the project remains actively maintained

If CompareCaracal is useful to you, considering a license purchase is a meaningful way to help sustain the open source ecosystem.

---

## License

CompareCaracal is © 2026 Glowing Cat Software, released under the GNU General Public License v3.0 or later.
