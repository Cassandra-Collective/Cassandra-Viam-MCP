use std::process::Command;

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_cvm-store"))
        .args(args)
        .output()
        .expect("spawn cvm-store");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

#[test]
fn migrate_import_check_rebuild_and_search_work_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("viam.db");
    let db = db.to_str().unwrap();

    let (code, out, _) = run(&["migrate", db]);
    assert_eq!(code, 0);
    assert!(out.contains("schema v5"), "{out}");

    assert_eq!(run(&["import-fixture", db]).0, 0);
    assert_eq!(run(&["check", db]).0, 0);
    let (code, out, _) = run(&["rebuild-fts", db]);
    assert_eq!(code, 0);
    assert!(out.contains("verified"), "{out}");

    let (code, out, _) = run(&["search", db, "hypothesis", "027"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("work:cassandra-synthetic/hypothesis-027"),
        "{out}"
    );
    assert!(
        !out.contains("proj-alpha-private"),
        "shared scope must not see the private note: {out}"
    );

    let (_, out, _) = run(&["search", db, "confidential", "--project", "proj-alpha"]);
    assert!(out.contains("proj-alpha-private/note-001"), "{out}");

    // ikinci aktarım boş olmayan depoda reddedilir
    let (code, _, err) = run(&["import-fixture", db]);
    assert_eq!(code, 1);
    assert!(err.contains("empty store"), "{err}");
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&[]).0, 2);
    assert_eq!(run(&["bogus", "x.db"]).0, 2);
}
