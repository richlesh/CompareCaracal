use std::fs;
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_comparecaracal"))
}

fn trees() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let l = d.path().join("l");
    let r = d.path().join("r");
    fs::create_dir_all(&l).unwrap();
    fs::create_dir_all(&r).unwrap();
    (d, l, r)
}

#[test]
fn compare_exit_codes() {
    let (_d, l, r) = trees();
    fs::write(l.join("a.txt"), "x").unwrap();
    fs::write(r.join("a.txt"), "x").unwrap();
    let s = bin()
        .args(["compare", "--mode", "bytes"])
        .arg(&l)
        .arg(&r)
        .output()
        .unwrap();
    assert_eq!(
        s.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&s.stderr)
    );
    fs::write(r.join("a.txt"), "y").unwrap();
    let s = bin()
        .args(["compare", "--mode", "bytes"])
        .arg(&l)
        .arg(&r)
        .output()
        .unwrap();
    assert_eq!(s.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&s.stdout).contains("a.txt"));
}

#[test]
fn compare_missing_folder_is_error_2() {
    let (_d, l, r) = trees();
    let s = bin()
        .arg("compare")
        .arg(l.join("nope"))
        .arg(&r)
        .output()
        .unwrap();
    assert_eq!(s.status.code(), Some(2));
}

#[test]
fn compare_json() {
    let (_d, l, r) = trees();
    fs::write(l.join("only.txt"), "x").unwrap();
    let s = bin()
        .args(["compare", "--json"])
        .arg(&l)
        .arg(&r)
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&s.stdout).unwrap();
    assert_eq!(v["identical"], false);
    assert_eq!(v["counts"]["left_only"], 1);
    assert_eq!(v["entries"][0]["status"], "left only");
}

#[test]
fn diff_prints_changes() {
    let (_d, l, r) = trees();
    fs::write(l.join("f"), "a\nb\nc\n").unwrap();
    fs::write(r.join("f"), "a\nB\nc\n").unwrap();
    let s = bin()
        .arg("diff")
        .arg(l.join("f"))
        .arg(r.join("f"))
        .output()
        .unwrap();
    assert_eq!(s.status.code(), Some(1));
    let out = String::from_utf8_lossy(&s.stdout);
    assert!(out.contains("- b") && out.contains("+ B"), "{out}");
}

#[test]
fn sync_requires_confirmation_without_tty() {
    let (_d, l, r) = trees();
    fs::write(l.join("a.txt"), "x").unwrap();
    let s = bin()
        .args(["sync", "--sync", "mirror-ltr"])
        .arg(&l)
        .arg(&r)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(s.status.code(), Some(2));
    assert!(!r.join("a.txt").exists());
}

#[test]
fn sync_dry_run_then_yes() {
    let (_d, l, r) = trees();
    fs::write(l.join("a.txt"), "x").unwrap();
    let dry = bin()
        .args(["sync", "--sync", "mirror-ltr", "--dry-run"])
        .arg(&l)
        .arg(&r)
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0));
    assert!(!r.join("a.txt").exists());
    let go = bin()
        .args(["sync", "--sync", "mirror-ltr", "--yes", "--permanent"])
        .arg(&l)
        .arg(&r)
        .output()
        .unwrap();
    assert_eq!(
        go.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&go.stderr)
    );
    assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "x");
}

#[test]
fn hash_mode_remembers_hashes_and_clear_cache_forgets_them() {
    let (d, l, r) = trees();
    let db = d.path().join("cache").join("h.sqlite3");
    fs::write(l.join("a.txt"), "same").unwrap();
    fs::write(r.join("a.txt"), "same").unwrap();
    let hash = |extra: &[&str]| {
        bin()
            .env("COMPARECARACAL_CACHE_DB", &db)
            .args(["compare", "--mode", "hash"])
            .args(extra)
            .arg(&l)
            .arg(&r)
            .output()
            .unwrap()
    };
    // --no-cache never creates the database.
    assert_eq!(hash(&["--no-cache"]).status.code(), Some(0));
    assert!(!db.exists());
    assert_eq!(hash(&[]).status.code(), Some(0));
    assert!(db.exists());
    let out = bin()
        .env("COMPARECARACAL_CACHE_DB", &db)
        .arg("clear-cache")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("cleared 2 "),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // Metadata mode never touches the cache.
    let (d2, _, _) = trees();
    let db2 = d2.path().join("m.sqlite3");
    bin()
        .env("COMPARECARACAL_CACHE_DB", &db2)
        .args(["compare"])
        .arg(&l)
        .arg(&r)
        .output()
        .unwrap();
    assert!(!db2.exists());
}

#[test]
fn merge3_clean_conflict_and_resolution() {
    let d = tempfile::tempdir().unwrap();
    let w = |n: &str, t: &str| {
        let p = d.path().join(n);
        fs::write(&p, t).unwrap();
        p
    };
    let base = w("base", "a\nb\nc\nd\ne\n");
    let left = w("left", "A\nb\nc\nd\ne\n");
    let right = w("right", "a\nb\nc\nd\nE\n");
    let s = bin()
        .arg("merge3")
        .arg(&base)
        .arg(&left)
        .arg(&right)
        .output()
        .unwrap();
    assert_eq!(
        s.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&s.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&s.stdout), "A\nb\nc\nd\nE\n");

    let right2 = w("right2", "X\nb\nc\nd\ne\n");
    let s = bin()
        .arg("merge3")
        .arg(&base)
        .arg(&left)
        .arg(&right2)
        .output()
        .unwrap();
    assert_eq!(s.status.code(), Some(1));
    let out = String::from_utf8_lossy(&s.stdout);
    assert!(
        out.contains("<<<<<<< left") && out.contains(">>>>>>> right"),
        "{out}"
    );

    let o = d.path().join("out");
    let s = bin()
        .args(["merge3", "--on-conflict", "right", "-o"])
        .arg(&o)
        .arg(&base)
        .arg(&left)
        .arg(&right2)
        .output()
        .unwrap();
    assert_eq!(
        s.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&s.stderr)
    );
    assert_eq!(fs::read_to_string(&o).unwrap(), "X\nb\nc\nd\ne\n");
}

#[test]
fn pick_remembers_first_item_and_clears() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("a.txt");
    fs::write(&a, "a").unwrap();
    let state = d.path().join("pick.txt");
    let run = |args: &[&str]| {
        bin()
            .env("COMPARECARACAL_PICK_FILE", &state)
            .args(args)
            .output()
            .unwrap()
    };
    let o = run(&["pick", "--clear"]);
    assert_eq!(o.status.code(), Some(0));
    let o = run(&["pick", a.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert!(state.exists());
    let o = run(&["pick"]);
    assert!(String::from_utf8_lossy(&o.stdout).contains("a.txt"));
    // Picking the same item as second keeps it remembered and opens nothing.
    let o = run(&["pick", "--compare", a.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).contains("second item"));
    let o = run(&["pick", "--clear"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(!state.exists());
    let o = run(&[
        "pick",
        "--compare",
        d.path().join("missing").to_str().unwrap(),
    ]);
    assert_eq!(o.status.code(), Some(2));
}
