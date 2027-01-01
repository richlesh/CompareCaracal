# PLAN_Merge: CompareCaracal 1.2.0

## Goal (user's exact requirements)
Branch `1.2.0` (worktree `cc-120`), version 1.1.2 -> 1.2.0.
1. Add horizontal scroll bars to file compare windows when content needs it (lines wider than the pane); keep side-by-side panes' scroll in sync.
2. Bug: dragging and dropping two files on the app icon opens a window with the two paths filled in but does NOT run the compare; it must start automatically.
3. Likewise automatically start a compare when two folders are dropped.
4. Right-clicking two selected files or folders in the OS file manager should offer "Open With CompareCaracal" that opens both in one compare (packaging: macOS Info.plist, Windows installer verbs, Linux .desktop MimeType inode/directory and %F). argv / open-file events with two paths from the OS must be handled (macOS delivers separate open-file events: collect for a short window and combine).
5. 3-way merge (base + left + right, merged output pane, conflict hunk navigation, take-left/right/both, manual edit, save), diff3-style, in core with tests.
Build and test the Rust workspace; GUI behaviours that cannot be driven on screen are flagged untested.

## Current state
- Rust workspace (core, cli, gui, launch), Slint 1.18 GUI, version 1.1.2 in `Cargo.toml` `[workspace.package]` and `README.md`.
- `core/src/textdiff.rs` (similar-based 2-way row diff), `core/src/merge.rs` (2-way hunk copy, join_like, safe write).
- `gui/ui/diff.slint`: TextDiffWindow, one ListView whose rows draw left+right halves (so vertical sync is inherent); text is clipped, no horizontal scroll.
- `gui/src/app.rs`: startup args -> `start_diff` / `start_compare`; `install_drag_and_drop`; `open_new_window`. `gui/src/open_macos.rs` handles `application:openURLs:` for a running app (takes first two URLs immediately). Cold launch goes through the kit's launcher shim (`glowingcat_rust_kit::launch`), which stops after the first open event.
- Packaging: `packaging/Info-extra.plist` (document types), `packaging/comparecaracal.desktop`, `packaging/windows/comparecaracal.iss` (Inno Setup, no WiX/NSIS).

## Design decisions
- H-scroll: put the ListView content in a fixed-width viewport wider than the pane (width = max line chars * char width, computed in Rust as `content-width`), with a shared `viewport-x` driving both halves; one horizontal ScrollBar below the panes. Sync is by construction (one x offset for both halves). Alternative (two ListViews with synced offsets) rejected: drift and more code.
- Auto-compare: startup and drop/open-file paths all funnel into one function that sets both paths and runs the compare (files -> text diff, folders -> folder compare), deferred to the event loop with a short timer so it works before the window is shown. Alternative: only fix startup; rejected because the in-app drop and Dock-drop paths are separate.
- Two-path collection: a `PathCollector` (pure, tested) that buffers paths and flushes after a ~400 ms quiet window; used by the running-app `openURLs`. For cold launch, a local launcher in `launch/` replaces the kit shim so it waits a short window after the first open event before exec.
- Packaging: Info.plist document types already include folder/item; add `NSServices`-free approach: multi-selection "Open With" in Finder sends one openURLs with both. Add `LSMultipleInstancesProhibited` stays unset. Windows: Inno `[Registry]` shell verbs on `Directory\shell` and `*\shell` with `MultiSelectModel=Player` is not enough for exactly 2 (Explorer launches one process per file unless a COM handler is used); use the single-instance collector approach: each launch passes one path to the exe and the exe forwards to a running instance via a local lock/socket... too large; recommended: register verb with `%1` and `MultiSelectModel=Player`, and the GUI waits briefly for a sibling launch (collector via a temp file in the cache dir). Linux: `MimeType=inode/directory;text/plain;application/octet-stream;` and `Exec=comparecaracal-gui %F`.
- 3-way merge: `core/src/merge3.rs`, diff3 via `similar` line diffs of base->left and base->right, chunking into Stable / LeftOnly / RightOnly / Both-same / Conflict regions; `Merge3` holds regions with a per-conflict resolution (Unresolved, Left, Right, Both(LR), Both(RL), Manual(text)); `merged_lines()`, `conflicts()`, `next_conflict/prev_conflict`, `resolve`, `output_text` with conflict markers when unresolved. GUI: new "Merge Three Files" window and File menu item, reusing the diff window style.

## Task checklist
- [x] PLAN, worktree, branch
- [x] core: merge3 module + tests
- [x] core: PathCollector + tests
- [x] gui: auto-start compare (startup, drop, open events)
- [x] gui: horizontal scrolling in diff window
- [ ] launch: local launcher (dropped: the kit launcher already collects an openURLs batch; the GUI now also completes a single-path start from a late open event)
- [x] packaging: plist, desktop, Inno Setup
- [x] gui: 3-way merge window + menu item
- [x] cli: `merge3` subcommand (added after the first round)
- [x] docs: README, UserGuide
- [x] version bump 1.2.0 (own commit)
- [x] cargo build / test / clippy; final PLAN copied back

## Verification
`cargo build --workspace`, `cargo test --workspace`, unit tests for merge3 and PathCollector; slint compile via build. GUI behaviours (scroll sync, drops, Finder verb) cannot be driven here: untested.

## Risks
- Slint ListView horizontal viewport semantics; cannot view on screen.
- Explorer multi-select verbs launch one process per file; handled best-effort.
- Replacing the kit launcher duplicates some code.

## Restart notes
Worktree: `$KIROCREW_SCRATCH/cc-120` (/Users/rich/.kiro/crew/scratch/8c91e018/cc-120), branch `1.2.0` from `main` (d2bc23b) in `/Users/rich/Development/Glowing Cat Projects/CompareCaracal`. Build: `cargo build --workspace`; test: `cargo test --workspace`; run: `cargo run -p comparecaracal-gui -- <left> <right>`.

## Outcome
Built with `cargo build --workspace`; `cargo test --workspace` and `cargo clippy --workspace` clean.
Untested (needs a screen / OS): horizontal scroll bar drag, wheel and sync; Dock/Finder drops and Open With; Windows Explorer verb (`%1 %2` with MultiSelectModel=Player); Linux file-manager Open With; the merge window UI (core logic is unit tested). Not done: Finder Services entry, CLI merge3, Windows per-item-process fallback.
Root cause note for bug 2: in-app drop and startup arg paths already called the compare; the likely failure was the macOS open event path (one-by-one events / start before event loop), so startup compare is now deferred 50 ms and events are collected 400 ms.

---

# Round 2: Quick Actions

## Goal (user's exact requirements)
Follow-up on branch `1.2.0` (worktree `cc-r2`), no new branch. Add a macOS Finder Quick Action to compare selected folders/files, and similar actions for Windows and Linux.
- (a) macOS: `Compare with CompareCaracal.workflow` (Automator bundle; Info.plist NSServices with NSSendFileTypes public.item / public.folder; document.wflow shell script: exactly two items -> open CompareCaracal with both, other counts -> notification/dialog). Install to ~/Library/Services; ship in `packaging/` with install script, in-app "Install Finder Quick Action..." menu item (and uninstall). `plutil -lint`. Evaluate an NSServices/NSMessage entry in the app's own Info.plist; pick one and document why.
- (b) Windows: Explorer context-menu entries for files and folders (IExplorerCommand only if feasible, else classic verbs in the Inno script) with two-step "Select Left to compare" / "Compare with selected", state in %LOCALAPPDATA%\CompareCaracal or via CLI `comparecaracal pick`.
- (c) Linux: Nautilus (nautilus-python), Dolphin (ServiceMenus .desktop), Nemo (.nemo_action), Thunar (custom action XML) with install script, same CLI.
- Shared CLI helper `comparecaracal pick <path>` (remembers first selection, opens GUI on second) with unit tests. README + UserGuide. Test what can run here; flag Windows/Linux untested. No signing/notarizing.

## Current state
- Branch 1.2.0 at 25a71a2 (version 1.2.0). `core/src/collect.rs` PathCollector (400 ms). GUI accepts two path args; macOS `open_new_window` uses `open -n <bundle> --args --new-window paths`. CLI at `Contents/Resources/bin/comparecaracal` in the app. Packaging: `packaging/Info-extra.plist`, `comparecaracal.desktop`, `windows/comparecaracal.iss` (Open With verb with MultiSelectModel=Player). macOS menu is native muda (`gui/src/menu_macos.rs`); `core` already depends on `dirs`.
- Main checkout has an untracked PLAN_Merge.md identical to the branch's committed one; it is overwritten at the end.

## Design decisions
- Pick logic lives in `core/src/pick.rs` (pure state machine + file storage, tested). CLI: `pick <path>` stores the left item; `pick --compare <path>` compares stored left with <path> (opens the GUI, clears state), or stores <path> when nothing is stored; `pick --clear`. State file: `COMPARECARACAL_PICK_FILE` or `<data_local_dir>/CompareCaracal/pick.txt` (= %LOCALAPPDATA%\CompareCaracal on Windows). A stored left that no longer exists is discarded.
- GUI launch from CLI: sibling `comparecaracal-gui`, else macOS app bundle via `open -n`, else PATH.
- macOS: Automator Quick Action workflow, not an app NSServices/NSMessage entry. Reasons: the app-side service needs an Objective-C service provider registered at runtime (objc2 class, NSRegisterServicesProvider), appears only after launch/pbs refresh of a signed bundle and needs the app running or launchable per service; the workflow is plain files, appears under Finder Quick Actions and Services, works without the app running, survives re-signing and can be installed/removed by a user-level copy. Script uses `open -n -a CompareCaracal --args a b` (new instance, so argv is delivered even if running). The workflow files are also embedded in the binary (`include_str!`) so the in-app menu item does not depend on the kit's bundle script shipping them; `core/src/quickaction.rs` writes/removes them (testable with a temp dir).
- Windows: classic verbs (IExplorerCommand needs a COM DLL, a new crate and MSIX/sparse package identity on Win11; not feasible untested). Verbs under `*\shell` and `Directory\shell` (`CompareCaracalSelectLeft`, `CompareCaracalCompare`) calling the console CLI `comparecaracal.exe pick`; accepts a brief console window flash (shortcut noted in the .iss). Existing "Open With" verb stays.
- Linux: all four file managers call the CLI (`comparecaracal pick` / `comparecaracal-gui %F` for two selected).

## Task checklist
- [x] Plan appended
- [x] core: pick module + tests
- [x] cli: `pick` subcommand + integration tests
- [x] core: quickaction module (macOS workflow files, install/uninstall) + tests
- [x] packaging/macos: workflow bundle, install/uninstall scripts, plutil -lint
- [x] gui: macOS File menu items Install / Remove Finder Quick Action
- [x] packaging/windows: Inno verbs
- [x] packaging/linux: nautilus, dolphin, nemo, thunar + install script
- [x] README + UserGuide
- [x] cargo test --workspace, clippy, fmt; final PLAN copied back

## Verification
plutil -lint, `bash -n`/shellcheck if present, cargo test/clippy/fmt, a manual `pick` run in a temp dir with a stub GUI. Untested: Windows verbs, all Linux file managers, Finder rendering of the Quick Action, the menu item click.

## Risks
- document.wflow hand-written (no Automator here); structure copied from known Automator output but unverified in Finder.
- Windows CLI is a console app (brief console window flash).

## Restart notes
Worktree `$KIROCREW_SCRATCH/cc-r2` (/Users/rich/.kiro/crew/scratch/8c91e018/cc-r2), branch `1.2.0`. Build `cargo build --workspace`, test `cargo test --workspace`.

## Outcome
Commits on `1.2.0` after the plan: core pick + quickaction modules and workflow bundle; CLI `pick` and `quick-action`; macOS install script + File menu items (Install / Remove Finder Quick Action); Inno verbs; Linux (Nautilus, Dolphin, Nemo, Thunar) + `install-linux.sh`; docs.
Ran: `plutil -lint` on both workflow plists, `bash -n` and `shellcheck` on both install scripts and the extracted workflow script, `py_compile` on the Nautilus extension, `xmllint` on the Thunar snippet, install/uninstall of the Linux script into temp dirs (including merging into an existing uca.xml), macOS script into a fake HOME, end-to-end `pick` with a stub GUI, `cargo test --workspace`, `cargo clippy --workspace --all-targets` (clean).
Untested: Finder showing/running the Quick Action (document.wflow was hand-written, not made in Automator; if Finder rejects it, re-save it once in Automator), the menu items' dialogs, the Windows verbs and Inno compile, every Linux file manager. Not signed or notarized. `comparecaracal pick --compare` when run from the macOS app bundle uses `open -n <bundle>`.
Note: `gui/src/license.rs` is gitignored, so I copied the main checkout's stub into the worktree to build the GUI (not committed).
