//! `comparecaracal`: command-line folder compare, file diff and sync.
//!
//! Exit status: 0 = no differences, 1 = differences found (or, for `sync`,
//! some actions failed; for `merge3`, conflicts left unresolved), 2 = error.

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use comparecaracal_core::compare::Phase;
use comparecaracal_core::hashcache::{HashCache, SqliteHashCache, DEFAULT_MAX_ENTRIES};
use comparecaracal_core::sync::{
    build_plan, execute, summarize, Action, ActionKind, DeleteMode, ExecOptions, Side, SyncMode,
};
use comparecaracal_core::textdiff::{
    diff_text, looks_binary, RowKind, TextDiffOptions, Whitespace,
};
use comparecaracal_core::{
    compare_dirs, CancelToken, CompareMode, CompareOptions, DiffEntry, Filter, Newer, Status,
};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "comparecaracal",
    version,
    about = "Compare, diff and sync folders and files"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compare two folders and list the differences.
    Compare(CompareArgs),
    /// Show a line diff of two text files.
    Diff(DiffArgs),
    /// Synchronize two folders.
    Sync(SyncArgs),
    /// Three-way merge of two edited text files against their common base.
    Merge3(Merge3Args),
    /// Remember a first item, then compare it with a second one (file managers
    /// that cannot pass two selected items at once).
    Pick(PickArgs),
    /// Install or remove the macOS Finder Quick Action.
    QuickAction(QuickActionArgs),
    /// Delete every hash remembered for `--mode hash`.
    ClearCache,
}

#[derive(Args)]
struct PickArgs {
    /// The selected file or folder.
    path: Option<PathBuf>,
    /// Treat `path` as the second item: compare it with the remembered one and
    /// open the GUI. Without a remembered item it is remembered instead.
    #[arg(long, requires = "path")]
    compare: bool,
    /// Forget the remembered item.
    #[arg(long, conflicts_with_all = ["path", "compare"])]
    clear: bool,
}

#[derive(Args)]
struct QuickActionArgs {
    #[arg(value_enum)]
    action: QuickActionOp,
}

#[derive(Clone, Copy, ValueEnum)]
enum QuickActionOp {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ModeArg {
    /// Size and modified time.
    Metadata,
    /// Size and BLAKE3 content hash.
    Hash,
    /// Size and byte-for-byte contents.
    Bytes,
}

#[derive(Args)]
struct Common {
    left: PathBuf,
    right: PathBuf,
    /// How to decide that two files are the same.
    #[arg(long, value_enum, default_value = "metadata")]
    mode: ModeArg,
    /// Only compare files matching this glob (repeatable).
    #[arg(long)]
    include: Vec<String>,
    /// Skip files and folders matching this glob (repeatable).
    #[arg(long)]
    exclude: Vec<String>,
    /// Skip only files matching this glob (repeatable).
    #[arg(long)]
    exclude_file: Vec<String>,
    /// Only compare files inside folders matching this glob (repeatable).
    #[arg(long)]
    include_folder: Vec<String>,
    /// Skip only folders matching this glob, with their contents (repeatable).
    #[arg(long)]
    exclude_folder: Vec<String>,
    /// Include names that start with a dot.
    #[arg(long)]
    hidden: bool,
    /// Modified times closer than this many seconds count as equal.
    #[arg(long, default_value_t = 2.0)]
    tolerance: f64,
    /// Follow symbolic links instead of comparing the link itself.
    #[arg(long)]
    follow_symlinks: bool,
    /// Do not read or write the hash cache (`--mode hash` only).
    #[arg(long)]
    no_cache: bool,
}

#[derive(Args)]
struct CompareArgs {
    #[command(flatten)]
    common: Common,
    /// Also list identical entries.
    #[arg(long)]
    all: bool,
    /// Print JSON instead of text.
    #[arg(long)]
    json: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum SpaceArg {
    Exact,
    Trim,
    All,
}

#[derive(Args)]
struct DiffArgs {
    left: PathBuf,
    right: PathBuf,
    /// How to treat whitespace differences.
    #[arg(long, value_enum, default_value = "exact")]
    ignore_space: SpaceArg,
    #[arg(long)]
    ignore_case: bool,
    /// Lines of unchanged context around each difference.
    #[arg(long, default_value_t = 3)]
    context: usize,
}

#[derive(Clone, Copy, ValueEnum)]
enum ConflictArg {
    /// Write `<<<<<<<` / `|||||||` / `=======` / `>>>>>>>` markers and exit 1.
    Markers,
    /// Take the left version of every conflict.
    Left,
    /// Take the right version of every conflict.
    Right,
    /// Take the left lines, then the right lines.
    Both,
    /// Take the base version of every conflict.
    Base,
}

#[derive(Args)]
struct Merge3Args {
    /// The common ancestor.
    base: PathBuf,
    /// Your version.
    left: PathBuf,
    /// The other version.
    right: PathBuf,
    /// Write the result here (atomically) instead of standard output.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// What to do with changes that conflict.
    #[arg(long, value_enum, default_value = "markers")]
    on_conflict: ConflictArg,
}

#[derive(Clone, Copy, ValueEnum)]
enum SyncArg {
    /// Make the right folder identical to the left.
    MirrorLtr,
    /// Make the left folder identical to the right.
    MirrorRtl,
    /// Copy new and newer items left to right. Never deletes.
    UpdateLtr,
    /// Copy new and newer items right to left. Never deletes.
    UpdateRtl,
    /// Copy new and newer items in both directions. Never deletes.
    TwoWay,
}

#[derive(Args)]
struct SyncArgs {
    #[command(flatten)]
    common: Common,
    /// What kind of synchronization to perform.
    #[arg(long, value_enum)]
    sync: SyncArg,
    /// Show the plan and exit without changing anything.
    #[arg(long)]
    dry_run: bool,
    /// Do not ask for confirmation.
    #[arg(long, short = 'y')]
    yes: bool,
    /// Delete permanently instead of moving to the trash.
    #[arg(long)]
    permanent: bool,
}

fn options(c: &Common) -> Result<CompareOptions> {
    if !(c.tolerance.is_finite() && c.tolerance >= 0.0) {
        bail!("--tolerance must be a non-negative number");
    }
    Ok(CompareOptions {
        mode: match c.mode {
            ModeArg::Metadata => CompareMode::Metadata,
            ModeArg::Hash => CompareMode::Hash,
            ModeArg::Bytes => CompareMode::Bytes,
        },
        mtime_tolerance: Duration::from_secs_f64(c.tolerance),
        filter: Filter {
            include_files: c.include.clone(),
            exclude_files: [c.exclude.clone(), c.exclude_file.clone()].concat(),
            include_folders: c.include_folder.clone(),
            exclude_folders: [c.exclude.clone(), c.exclude_folder.clone()].concat(),
            show_hidden: c.hidden,
        },
        follow_symlinks: c.follow_symlinks,
        hash_cache: if c.no_cache || c.mode != ModeArg::Hash {
            None
        } else {
            open_cache()
        },
    })
}

/// Where hashes are remembered. `COMPARECARACAL_CACHE_DB` overrides the
/// default per-user location.
fn cache_path() -> Option<PathBuf> {
    std::env::var_os("COMPARECARACAL_CACHE_DB")
        .map(PathBuf::from)
        .or_else(SqliteHashCache::default_path)
}

/// The hash cache, or `None` (with a warning) when it cannot be opened, so a
/// broken cache never stops a compare.
fn open_cache() -> Option<Arc<dyn HashCache>> {
    let path = cache_path()?;
    match SqliteHashCache::open(&path, DEFAULT_MAX_ENTRIES) {
        Ok(c) => Some(Arc::new(c)),
        Err(e) => {
            eprintln!("warning: hash cache unavailable: {e}");
            None
        }
    }
}

fn cmd_pick(a: PickArgs) -> Result<ExitCode> {
    use comparecaracal_core::pick::{self, PickOutcome};
    let Some(state) = pick::default_state_file() else {
        bail!("no place to remember the selection");
    };
    if a.clear {
        pick::clear(&state)?;
        return Ok(ExitCode::SUCCESS);
    }
    let Some(path) = a.path else {
        match pick::stored_left(&state) {
            Some(p) => println!("left: {}", p.display()),
            None => println!("nothing selected"),
        }
        return Ok(ExitCode::SUCCESS);
    };
    // Not canonicalize: on Windows that yields `\\?\` paths.
    if path.symlink_metadata().is_err() {
        bail!("cannot read {}", path.display());
    }
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    if !a.compare {
        pick::select_left(&state, &path)?;
        println!("left: {}", path.display());
        return Ok(ExitCode::SUCCESS);
    }
    match pick::pick_second(&state, &path)? {
        PickOutcome::Stored => println!("left: {} (now pick the second item)", path.display()),
        PickOutcome::Compare { left, right } => open_gui(&left, &right)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// Open the GUI on two paths: the GUI next to this executable, the macOS app
/// bundle this executable is inside, or `comparecaracal-gui` on PATH.
fn open_gui(left: &Path, right: &Path) -> Result<()> {
    use std::process::Command;
    let gui_name = format!("comparecaracal-gui{}", std::env::consts::EXE_SUFFIX);
    let exe = std::env::current_exe().ok();
    let sibling = exe
        .as_ref()
        .and_then(|e| e.parent())
        .map(|d| d.join(&gui_name))
        .filter(|p| p.is_file());
    let bundle = exe.as_ref().and_then(|e| {
        e.ancestors()
            .find(|p| p.extension().is_some_and(|x| x == "app"))
    });
    let mut cmd = match (sibling, bundle) {
        (Some(gui), _) => Command::new(gui),
        (None, Some(app)) if cfg!(target_os = "macos") => {
            let mut c = Command::new("open");
            c.arg("-n").arg(app).arg("--args");
            c
        }
        _ => Command::new(&gui_name),
    };
    cmd.arg(left)
        .arg(right)
        .spawn()
        .with_context(|| format!("cannot start {gui_name}"))?;
    Ok(())
}

fn cmd_quick_action(a: QuickActionArgs) -> Result<ExitCode> {
    use comparecaracal_core::quickaction;
    let Some(dir) = quickaction::services_dir() else {
        bail!("no home folder");
    };
    match a.action {
        QuickActionOp::Install => {
            let b = quickaction::install(&dir)?;
            println!("installed {}", b.display());
        }
        QuickActionOp::Uninstall => {
            if quickaction::uninstall(&dir)? {
                println!("removed the Quick Action from {}", dir.display());
            } else {
                println!("the Quick Action was not installed");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_clear_cache() -> Result<ExitCode> {
    let Some(path) = cache_path() else {
        bail!("no cache location is available");
    };
    if !path.exists() {
        println!("hash cache is already empty");
        return Ok(ExitCode::SUCCESS);
    }
    let cache =
        SqliteHashCache::open(&path, DEFAULT_MAX_ENTRIES).map_err(|e| anyhow::anyhow!("{e}"))?;
    let n = cache.len();
    cache.clear();
    println!("cleared {n} remembered hashes");
    Ok(ExitCode::SUCCESS)
}

fn status_label(e: &DiffEntry) -> &'static str {
    match (e.status, e.newer) {
        (Status::Identical, _) => "same",
        (Status::LeftOnly, _) => "left only",
        (Status::RightOnly, _) => "right only",
        (Status::TypeMismatch, _) => "type differs",
        (Status::Error, _) => "error",
        (Status::Different, Some(Newer::Left)) => "left newer",
        (Status::Different, Some(Newer::Right)) => "right newer",
        (Status::Different, None) => "different",
    }
}

fn run_compare(c: &Common) -> Result<(comparecaracal_core::DiffResult, CompareOptions)> {
    let opts = options(c)?;
    let show_progress = std::io::stderr().is_terminal();
    let result = compare_dirs(&c.left, &c.right, &opts, &CancelToken::new(), &|p| {
        if show_progress && p.phase == Phase::Comparing && p.total > 0 {
            eprint!("\rcomparing {}/{}", p.done, p.total);
            if p.done == p.total {
                eprintln!();
            }
        }
    })
    .map_err(|e| anyhow::anyhow!(e))?;
    Ok((result, opts))
}

fn cmd_compare(a: CompareArgs) -> Result<ExitCode> {
    let (res, _) = run_compare(&a.common)?;
    let counts = res.counts();
    if a.json {
        let entries: Vec<_> = res
            .entries
            .iter()
            .filter(|e| a.all || e.status != Status::Identical)
            .map(|e| {
                serde_json::json!({
                    "path": e.rel.to_string_lossy(),
                    "status": status_label(e),
                    "folder": e.is_dir(),
                    "left_size": e.left.as_ref().map(|m| m.size),
                    "right_size": e.right.as_ref().map(|m| m.size),
                    "error": e.error,
                })
            })
            .collect();
        let out = serde_json::json!({
            "identical": res.is_identical(),
            "counts": {
                "identical": counts.identical, "different": counts.different,
                "left_only": counts.left_only, "right_only": counts.right_only,
                "type_mismatch": counts.mismatch, "error": counts.error,
            },
            "scan_errors": res.errors,
            "entries": entries,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        for e in &res.entries {
            if !a.all && e.status == Status::Identical {
                continue;
            }
            let slash = if e.is_dir() { "/" } else { "" };
            let mut line = format!("{:<12} {}{}", status_label(e), e.rel.display(), slash);
            if let Some(err) = &e.error {
                line.push_str(&format!("  ({err})"));
            }
            println!("{line}");
        }
        for err in &res.errors {
            eprintln!("warning: {err}");
        }
        println!(
            "{} different, {} left only, {} right only, {} identical{}",
            counts.different + counts.mismatch,
            counts.left_only,
            counts.right_only,
            counts.identical,
            if counts.error > 0 {
                format!(", {} errors", counts.error)
            } else {
                String::new()
            }
        );
    }
    Ok(if res.is_identical() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn read_text(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
    if looks_binary(&bytes) {
        bail!("{} looks like a binary file", p.display());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn cmd_diff(a: DiffArgs) -> Result<ExitCode> {
    let (l, r) = (read_text(&a.left)?, read_text(&a.right)?);
    let diff = diff_text(
        &l,
        &r,
        &TextDiffOptions {
            whitespace: match a.ignore_space {
                SpaceArg::Exact => Whitespace::Exact,
                SpaceArg::Trim => Whitespace::Trim,
                SpaceArg::All => Whitespace::All,
            },
            ignore_case: a.ignore_case,
        },
    );
    if diff.is_identical() {
        return Ok(ExitCode::SUCCESS);
    }
    println!("--- {}\n+++ {}", a.left.display(), a.right.display());
    // Print each hunk with context, merging hunks whose context overlaps.
    let n = diff.rows.len();
    let mut show = vec![false; n];
    for h in &diff.hunks {
        let from = h.start.saturating_sub(a.context);
        let to = (h.end + a.context).min(n);
        show[from..to].iter_mut().for_each(|s| *s = true);
    }
    let mut last_shown = true;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for (i, row) in diff.rows.iter().enumerate() {
        if !show[i] {
            last_shown = false;
            continue;
        }
        if !last_shown {
            writeln!(out, "@@")?;
            last_shown = true;
        }
        let l = row.left.as_ref();
        let r = row.right.as_ref();
        match row.kind {
            RowKind::Equal => writeln!(out, "  {}", l.unwrap().text)?,
            RowKind::Changed => {
                writeln!(out, "- {}", l.unwrap().text)?;
                writeln!(out, "+ {}", r.unwrap().text)?;
            }
            RowKind::LeftOnly => writeln!(out, "- {}", l.unwrap().text)?,
            RowKind::RightOnly => writeln!(out, "+ {}", r.unwrap().text)?,
        }
    }
    Ok(ExitCode::from(1))
}

fn describe(a: &Action) -> String {
    let what = match &a.kind {
        ActionKind::Copy { from: Side::Left } => "copy  left -> right".to_string(),
        ActionKind::Copy { from: Side::Right } => "copy  right -> left".to_string(),
        ActionKind::MakeDir { on: Side::Left } => "mkdir on left".to_string(),
        ActionKind::MakeDir { on: Side::Right } => "mkdir on right".to_string(),
        ActionKind::Delete { on: Side::Left } => "delete from left".to_string(),
        ActionKind::Delete { on: Side::Right } => "delete from right".to_string(),
        ActionKind::Skip => "skip".to_string(),
    };
    match &a.note {
        Some(n) => format!("{what:<20} {}  ({n})", a.rel.display()),
        None => format!("{what:<20} {}", a.rel.display()),
    }
}

fn cmd_merge3(a: Merge3Args) -> Result<ExitCode> {
    use comparecaracal_core::merge3::{Merge3, Resolution};
    let (b, l, r) = (
        read_text(&a.base)?,
        read_text(&a.left)?,
        read_text(&a.right)?,
    );
    let mut m = Merge3::new(&b, &l, &r);
    let total = m.conflicts().len();
    let how = match a.on_conflict {
        ConflictArg::Markers => None,
        ConflictArg::Left => Some(Resolution::Left),
        ConflictArg::Right => Some(Resolution::Right),
        ConflictArg::Both => Some(Resolution::Both),
        ConflictArg::Base => Some(Resolution::Base),
    };
    if let Some(how) = how {
        m.resolve_all_unresolved(how);
    }
    let left_over = m.unresolved_count();
    let text = m.merged_text();
    match &a.output {
        Some(p) => comparecaracal_core::merge::save_text(p, &text)
            .map_err(|e| anyhow::anyhow!("writing {}: {e}", p.display()))?,
        None => std::io::stdout().write_all(text.as_bytes())?,
    }
    if left_over > 0 {
        eprintln!("{left_over} conflict(s) left unresolved (conflict markers written)");
        Ok(ExitCode::from(1))
    } else {
        if total > 0 {
            eprintln!("{total} conflict(s) resolved automatically");
        }
        Ok(ExitCode::SUCCESS)
    }
}

fn cmd_sync(a: SyncArgs) -> Result<ExitCode> {
    let mode = match a.sync {
        SyncArg::MirrorLtr => SyncMode::Mirror { from: Side::Left },
        SyncArg::MirrorRtl => SyncMode::Mirror { from: Side::Right },
        SyncArg::UpdateLtr => SyncMode::Update { from: Side::Left },
        SyncArg::UpdateRtl => SyncMode::Update { from: Side::Right },
        SyncArg::TwoWay => SyncMode::TwoWay,
    };
    let (res, _) = run_compare(&a.common)?;
    let plan = build_plan(&res, mode);
    for act in &plan {
        println!("{}", describe(act));
    }
    let s = summarize(&plan);
    println!(
        "{} copies ({} bytes), {} folders, {} deletions, {} skipped",
        s.copies, s.bytes, s.dirs, s.deletes, s.skipped
    );
    if s.copies + s.dirs + s.deletes == 0 {
        println!("Nothing to do.");
        return Ok(ExitCode::SUCCESS);
    }
    if a.dry_run {
        return Ok(ExitCode::SUCCESS);
    }
    if !a.yes {
        if !std::io::stdin().is_terminal() {
            bail!("refusing to change files without confirmation; pass --yes or --dry-run");
        }
        eprint!("Proceed? [y/N] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Cancelled.");
            return Ok(ExitCode::SUCCESS);
        }
    }
    let report = execute(
        &plan,
        &a.common.left,
        &a.common.right,
        &ExecOptions {
            delete_mode: if a.permanent {
                DeleteMode::Permanent
            } else {
                DeleteMode::Trash
            },
        },
        &CancelToken::new(),
        &|_| {},
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    for (p, err) in &report.failed {
        eprintln!("failed: {}: {err}", p.display());
    }
    println!(
        "{} done, {} failed, {} bytes copied",
        report.succeeded,
        report.failed.len(),
        report.bytes_copied
    );
    Ok(if report.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let r = match cli.command {
        Cmd::Compare(a) => cmd_compare(a),
        Cmd::Diff(a) => cmd_diff(a),
        Cmd::Sync(a) => cmd_sync(a),
        Cmd::Merge3(a) => cmd_merge3(a),
        Cmd::Pick(a) => cmd_pick(a),
        Cmd::QuickAction(a) => cmd_quick_action(a),
        Cmd::ClearCache => cmd_clear_cache(),
    };
    match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}
