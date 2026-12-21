# CompareCaracal: Implementation Plan

A cross-platform folder/file compare, merge and sync utility (in the spirit of Beyond Compare and Meld).
Written in Rust. Targets: Linux (x64, arm64), Windows (x64, arm64), macOS (arm64 only). Light and dark themes.

This plan reuses the conventions found in `SpaceServal` and `TagTiger` (same workspace layout, Slint UI,
license/settings/About code, packaging scripts and GitHub workflows).

---

## 1. What we reuse from SpaceServal / TagTiger

| Area | Source | Plan for CompareCaracal |
|---|---|---|
| Workspace layout | TagTiger (`core`, `cli`, `gui`, `launch`) | Same four crates. Compare/diff/sync logic lives in `core` so it is unit-testable without a UI and shared with the CLI. |
| UI toolkit | Slint 1.18 (femtovg/winit) | Same. Keeps the single-binary, no-runtime-dependency story. |
| Theme | `Theme` global in `app.slint`, `linux_theme.rs`, `macos_theme.rs`, `win_theme.rs`, `sys_colors.rs` | Copy as is. Extend the `Theme` global with diff colors (added, removed, changed, moved, conflict, ignored) for both palettes. |
| About / Splash / License / Settings dialogs | `app.slint`, `app.rs`, `license_mgr.rs` | Copy and rename. Settings JSON gains compare-specific fields (see 6). |
| License keys | `license_mgr.rs` (HMAC-SHA256 over email), `generate_license_key.py`, git-ignored `gui/src/license.rs`, `LICENSE_SALT` secret | Same scheme with a new salt. |
| macOS menu + Open-With | `menu_macos.rs`, `launch` shim | Same. Open-With and drag onto the Dock icon pass two folders/files as arguments. |
| Packaging | `packaging/macos_bundle.sh`, `windows/*.iss`, `.desktop`, `entitlements.plist`; `cargo-deb`, `cargo-generate-rpm` metadata in `gui/Cargo.toml` | Same, renamed. The app icon is a placeholder until you supply it. |
| Workflows | `.github/workflows/ci.yml`, `release.yml` | Same, with the architecture changes in section 9. |
| Build config | `.cargo/config.toml` (static CRT on Windows), `Cross.toml` (arm64 Linux libs) | Same. |

New code is what is specific to comparing: the engine, the diff views, merge, and sync.

---

## 2. Scope

### MVP (v1.0)
- **Folder compare**: two sides, recursive, side-by-side tree with status per item (identical, different, left-only, right-only, newer/older).
- **Compare criteria**: size + modified time (fast), or content hash (BLAKE3, computed fresh each run in v1), or byte-by-byte. Optional timestamp tolerance (for FAT/network shares with 2s granularity and DST shifts).
- **File compare (text)**: side-by-side line diff with intra-line highlighting, synchronized scrolling, next/previous difference, ignore whitespace/case/line endings.
- **Copy/sync actions**: copy left→right, right→left, delete, move to trash, with a preview ("dry run") list and confirmation. Mirror, update and two-way sync modes.
- **Merge**: copy single hunks left/right, edit in place, save.
- **Filters**: include/exclude globs, `.gitignore`-style rules, hidden files, size/date limits, symlink handling.
- **Session handling**: recent comparisons, reopen last session, command line `comparecaracal-gui <left> <right>`.
- **CLI for end users**: `comparecaracal compare|sync` shipped in every package (not just a test tool). Exit code reflects differences found.
- **Themes, About, Settings, License, native menus** per section 1.

### v2 (after 1.0)
- Three-way merge (base, left, right) with a conflict list.
- Binary/hex compare, image compare (side-by-side, overlay, pixel diff).
- Remote sides: SFTP (reusing ideas from TransferJaguar), then S3-compatible storage.
- Archive sides: browse and compare inside zip/tar (shares code with ArchiveSphynx if desired).
- Saved sync profiles and a headless `compare-caracal-cli sync profile.json` for scheduled runs.
- Syntax highlighting in the diff view.
- Folder watch (`notify`) to refresh when files change.
- Move/rename detection (same hash, different path).

### Out of scope for v1
Version-control integration, document formats (Word, PDF, Excel), plugin system, built-in cloud accounts.

---

## 3. Architecture

```
CompareCaracal/
  Cargo.toml              workspace; version in [workspace.package]
  core/                   pure Rust, no UI dependencies
    src/
      fs/                 Backend trait + LocalFs (later SftpFs, ArchiveFs)
      scan.rs             parallel directory walker -> entry stream
      compare.rs          folder comparison, criteria, filters -> DiffTree
      hash.rs             BLAKE3 streaming hash, cancellable
      textdiff.rs         line diff + intra-line diff (similar crate)
      merge.rs            2-way hunk apply, 3-way merge (v2)
      sync.rs             plan builder (actions) + executor with progress/cancel
      filter.rs           glob / ignore rules
      session.rs          saved sessions / profiles (serde)
      encoding.rs         BOM + charset detection, line-ending handling
  cli/                    compare / sync from the terminal, exit code = differences found
  gui/                    Slint app (see 5)
  launch/                 macOS Open-With shim (copied from SpaceServal)
  packaging/              same layout as SpaceServal
  .github/workflows/      ci.yml, release.yml
```

Key design points:

1. **Backend trait** (`list`, `stat`, `open_read`, `open_write`, `remove`, `rename`, `mkdir`). v1 ships only `LocalFs`. Everything above it works on the trait, so SFTP and archive sides are additive and not a rewrite.
2. **Streaming, cancellable, multithreaded scan.** Use `ignore`/`walkdir` plus `rayon` for hashing. Results stream to the UI through a channel so the tree populates while scanning. Every long operation takes a cancel token and a progress callback.
3. **Two-phase compare.** Phase 1 compares metadata (cheap). Phase 2 hashes only same-size, different-time candidates when the user selects content mode. Items are marked "pending" until phase 2 finishes.
4. **Sync is plan-then-execute.** `sync.rs` first produces an immutable list of `Action`s (copy, overwrite, delete, mkdir, set-mtime). The UI shows and edits that list. The executor then applies it. This gives dry run, per-item override, undo information, and testability for free.
5. **Safe writes.** Copy to a temp file in the destination directory, `fsync`, then atomic rename. Preserve mtime, permissions, and (where supported) xattrs. Deletes go to the OS trash by default (`trash` crate), with a "permanent delete" option behind a confirmation.
6. **Text handling.** Read as bytes, detect encoding (BOM then `chardetng`/`encoding_rs`), preserve original encoding and line endings on save. Files above a size limit (default 50 MB) fall back to hash/byte compare with a notice.
7. **Diff algorithm.** `similar` crate (Myers/patience) for lines, with a word/char diff on changed line pairs. Hunk list is the single model used by rendering, navigation, and merge.

### 3a. Hash cache (implemented)

Implemented in `core/src/hashcache.rs`. Design notes follow. The key is the absolute file path (volume identity
is not used yet); the stamp is size + mtime ns + inode + ctime ns (size and mtime on Windows); a hash is stored only
if the stamp is unchanged after reading. GUI Settings has a switch and "Clear hash cache"; the CLI has
`--no-cache` and `clear-cache`. Not done: the "verify with fresh hash" option for Sync.

Original plan: add a `HashCache` trait in `core` with a SQLite
implementation (`rusqlite`) stored in the per-user data directory. Decided against per-folder
`.comparecaracal/checksums.json` files: they pollute compared/synced trees, fail on read-only media, go stale
silently, can be tampered with, and need locking.

- Key: volume identity (UUID where available) + relative path. Value: size, mtime (ns), BLAKE3 hash, and on Unix inode + ctime.
- A cached hash is used only when every stored field still matches the file; otherwise rehash.
- Sync offers "verify with fresh hash" to bypass the cache.
- Never writes into user folders. Settings gets "Clear cache" and a size cap with least-recently-used pruning.
- Pays off most with SFTP (remote hashing is expensive); key by host + path there.
- v1 code should call hashing through a small interface so the cache can be added without touching callers.
- Optional later: opt-in single sidecar file at the compare root for portable cache.

### Crate shortlist (verify versions when starting)
`similar`, `blake3`, `rayon`, `ignore`, `globset`, `walkdir`, `trash`, `notify`, `encoding_rs`, `chardetng`, `filetime`, `crossbeam-channel`, `serde`/`serde_json`, `anyhow`/`thiserror`, `tracing`, `dirs`, `hmac`/`sha2`, `tempfile` (tests), `proptest` (tests), `slint`, `rfd` (native file dialogs).

---

## 4. Main technical risk: the Slint diff view

Slint has no virtualized, multi-pane, syntax-aware text viewer. SpaceServal and TagTiger do not need one. This is the largest unknown, so it is prototyped first.

Approach:
- Render each pane as a `ListView` of line rows backed by a `VecModel`, so only visible rows are instantiated. A line row draws a gutter number, a background tint from the hunk type, and the text with intra-line highlight spans (a few `Rectangle`s behind a `Text`, or a row of styled `Text` segments).
- Synchronize panes by sharing one `viewport-y` property. Draw a center "connector" strip between the panes (like Meld) from the hunk list.
- Use a monospaced font, so column math for highlights is exact.
- Editing: v1 uses a per-line edit mode (click a line, edit it with a `TextInput`) plus hunk-level copy. A full free-form editor is not required for the MVP.
- Target: smooth scrolling at 100k lines.

**Spike (Phase 0)**: build this in about a week and measure on a 100k-line file. If it can't hold 60 fps scrolling, fallback options are (a) a custom Slint element that draws visible lines in one pass using a Rust-side renderer, or (b) chunked models with line caching. The decision is made before committing to the rest of the schedule.

Likewise for the folder tree: use a flattened `VecModel` of visible rows with expand/collapse handled in Rust, so very large trees (500k entries) stay responsive.

---

## 5. User interface

- **Start screen**: two path fields with Browse buttons, drag-and-drop of folders/files, recent sessions list, and a mode switcher (Folder / Text / Binary / Image).
- **Folder view**: toolbar (Compare, Refresh, Expand all, filters, "show: all / differences / identical / left only / right only"), a two-column tree with icons, size, modified time, and a center column of action arrows. Right-click and keyboard shortcuts for copy/delete/open diff. Double-click opens the file compare in a new tab.
- **Tabs** for multiple concurrent comparisons.
- **File view**: two panes, hunk connectors, a thin overview minimap showing hunk locations, a status bar (line/column, encoding, line endings, diff count).
- **Sync dialog**: summary (N copies, M deletes, bytes), the action list with per-row checkboxes, a progress bar and Cancel.
- **Menus**: native menu on macOS (reuse `menu_macos.rs`); in-window menu bar on Linux/Windows.
- **Theme**: light/dark selectable in Settings with live preview, following the SpaceServal behavior (Cancel reverts). Diff colors are defined in the `Theme` global with tested contrast in both palettes. Colors must not be the only signal: status icons and a text label in the tooltip too.
- **Accessibility and input**: full keyboard navigation (F7/F8 or Alt+Up/Down for previous/next difference, Ctrl/Cmd+R refresh), font-size setting (already in Settings), HiDPI.

---

## 6. Settings (extends `Settings` in `license_mgr.rs`)

Existing: `theme`, `font_size`, `license_email`, `license_key`.
New: default compare mode, timestamp tolerance, ignore-whitespace/case/EOL defaults, default filters, confirm-before-delete, use-trash, follow-symlinks, show-hidden, max text file size, tab width, recent sessions (capped at 20), window geometry, last folders. Stored in the same per-user private config directory, with the same migration/permission handling (`write_private`, `ensure_private_dir`).

---

## 7. Phases

Estimates are for focused work in sessions together. Each phase ends with working, tested code.

| Phase | Deliverable | Notes |
|---|---|---|
| **0. Spike** | Slint virtualized diff pane with 100k lines; folder tree model with 500k rows | De-risks section 4. Throwaway or kept if it works. |
| **1. Scaffold** | Workspace, crates, theme, About/Splash/License/Settings, macOS menu and launcher, build.rs icon embedding, placeholder icon, CI workflow green on 3 OSes | Mostly copy/rename from SpaceServal. |
| **2. Core compare** | `fs`, `scan`, `filter`, `compare` (metadata + hash), `DiffTree`, CLI `compare` command with exit codes, unit and integration tests | No UI yet. Fixtures built with `tempfile`. |
| **3. Folder view** | Tree UI, status icons, filters, progress and cancel, open-in-diff, context menu | |
| **4. Text diff** | `textdiff` + `encoding`, file view with connectors, intra-line highlight, navigation, ignore options | |
| **5. Merge and edit** | Hunk copy, per-line edit, save with encoding/EOL preserved, undo/redo | |
| **6. Sync** | `sync` planner + executor, dry-run dialog, trash/permanent delete, atomic copy, mtime/permission preservation, mirror/update/two-way | Most safety-critical: heaviest testing. |
| **7. Sessions and polish** | Recent sessions, drag-and-drop, tabs, keyboard shortcuts, error reporting, large-file fallback | |
| **8. Release pipeline** | Five-target release workflow, signing/notarization, installers, Installer-catalog entry, website page | See section 9. |
| **10. v2** | SQLite hash cache, 3-way merge, binary/image compare, SFTP, archives, profiles, watch mode | Prioritized after v1 feedback. |

---

## 8. Testing strategy

- **core**: unit tests per module; table-driven tests for compare criteria (size/mtime/hash/tolerance); property tests (`proptest`) that applying the computed diff to the left text yields the right text, and that merge(a, a, b) == b; sync tests that run a plan against a temp directory and assert the resulting tree, including interrupted-copy cases (temp file never replaces the target).
- **Edge cases**: symlinks and loops, case-only renames on case-insensitive filesystems, Unicode normalization (NFC vs NFD on macOS), long paths and reserved names on Windows, permission-denied entries, sparse and zero-length files, files that change during scan, CRLF/LF/mixed, BOM variants, non-UTF-8 text.
- **gui**: worker integration tests like TagTiger's `gui/tests/worker_integration.rs` that drive the controller without a window.
- **CI**: `cargo fmt --check`, `clippy -D warnings`, `cargo test --workspace` on Ubuntu, macOS, Windows (as in SpaceServal). Add an arm64 Linux and Windows arm64 build-only check on PRs touching build config.
- **Manual release checklist**: smoke-test each of the five packages (launch, compare two folders, theme switch, license entry).
- **Performance targets**: 100k-file metadata compare in a few seconds on SSD; UI stays responsive during scan; memory use is linear in entry count (about 200 bytes per entry).

---

## 9. Build, packaging and CI/CD (five targets)

Targets (five; macOS is arm64 only, like SpaceServal):

| OS | x64 | arm64 | Package |
|---|---|---|---|
| Linux | `x86_64-unknown-linux-gnu` | `aarch64-unknown-linux-gnu` | `.deb`, `.rpm`, `.tar.gz` |
| macOS | not built | `aarch64-apple-darwin` | signed + notarized `.dmg` |
| Windows | `x86_64-pc-windows-msvc` | `aarch64-pc-windows-msvc` | signed Inno Setup `-Setup.exe` |

Changes from SpaceServal's `release.yml`:
- **macOS is arm64 only**, identical to SpaceServal's matrix. No x64 or universal build.
- Keep: the `prepare` job that bumps `[workspace.package]` version and tags, `cross` plus the `Cross.toml` pre-build hook for arm64 Linux, `+crt-static` for both Windows targets, Developer ID signing plus `notarytool` and stapling, Azure Trusted Signing, Inno Setup installers, artifact upload, and `softprops/action-gh-release`.
- Rename artifacts to `CompareCaracal-<target>.<ext>` and the binary to `comparecaracal-gui`.
- Required GitHub secrets (same names as SpaceServal): `LICENSE_SALT`, `APPLE_CERTIFICATE_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_API_KEY`, `APPLE_API_KEY_ID`, `APPLE_API_ISSUER`, and the `AZURE_*` set.
- The Linux build runs on `ubuntu-22.04` for a low glibc floor.
- Linux packages depend on the same libraries as SpaceServal (fontconfig, X11, xkbcommon, GL). The CLI binary `comparecaracal` ships in every package (`/usr/bin/comparecaracal`, inside the macOS `.app` with an optional symlink, and in the Windows installer with an optional PATH entry).

After the first release: add CompareCaracal to the Glowing Cat Installer catalog and add `website/CompareCaracal.html` modeled on `TagTiger.html`.

---

## 10. Licensing and distribution

Follow the existing model: GPL-3.0-or-later source, with the license key unlocking the "supporter" state (no splash, About thank-you). `license.rs` is git-ignored and generated by `build.rs` from `LICENSE_SALT`. Create a new salt for this product and extend `generate_license_key.py` with the new product name.

---

## 11. Decisions (resolved)

1. macOS: single arm64 `.dmg`; no x64, no universal binary.
2. GUI toolkit: Slint, if the Phase 0 spike shows it can handle the diff pane (fallbacks in section 4).
3. Three-way merge and SFTP: deferred to v2.
4. CLI: shipped to end users in all packages.
5. Licensing: same GPL-3.0-or-later plus supporter-key model as SpaceServal.
6. Hash cache: central SQLite database (done), plus incremental refresh after copy, move, rename and delete (`DiffResult::refresh_entries`).

Still open: GitHub repo name/URL for `repository` in Cargo.toml (currently placeholder `yourname`, as in the other projects).

## 12. Status

Phase 0 and Phase 1 in progress. Order:

Phase 0 (the Slint diff-pane spike) followed by Phase 1 (scaffold). The scaffold is mostly mechanical copying from SpaceServal, and the spike tells us early whether the UI approach holds.
