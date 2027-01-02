mod common;
use common::*;
use std::process::Command;

#[path = "common/provider.rs"]
mod provider;

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_cvm-sync"))
        .args(args)
        .output()
        .expect("spawn cvm-sync");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into(),
        String::from_utf8_lossy(&out.stderr).into(),
    )
}

#[test]
fn run_once_status_and_run_if_due_work_end_to_end() {
    let env = Env::with(|r| {
        seed_cassandra_like(r);
    });
    let cfg_path = env.dir.path().join("sync.toml");
    std::fs::write(
        &cfg_path,
        config_toml(env.remote.path(), &env.mirror_dir(), 100, 100_000, "shared"),
    )
    .unwrap();
    let db = env.dir.path().join("cli.db");
    let (cfg, db) = (cfg_path.to_str().unwrap(), db.to_str().unwrap());

    let (code, out, err) = run(&["status", cfg, db.replace("cli.db", "nope.db").as_str()]);
    assert_eq!(
        code, 1,
        "status on a missing database is an error: {out}{err}"
    );

    let (code, out, err) = run(&["run-once", cfg, db]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("PUBLISHED") && out.contains("5 mapped"),
        "{out}"
    );

    let (code, out, _) = run(&["status", cfg, db]);
    assert_eq!(code, 0);
    for needle in [
        "runs recorded:        1",
        "consecutive failures: 0",
        "freshness:            Fresh",
        "current publication:  #1",
    ] {
        assert!(out.contains(needle), "missing `{needle}` in:\n{out}");
    }

    let (code, out, _) = run(&["run-if-due", cfg, db]);
    assert_eq!(code, 0);
    assert!(out.contains("not due yet"), "{out}");

    // Uzak depo kaybolur → run-once kod 1 döndürür, durum hatayı gösterir.
    std::fs::rename(
        env.remote.path().join(".git"),
        env.remote.path().join(".git.off"),
    )
    .unwrap();
    let (code, out, _) = run(&["run-once", cfg, db]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("FAILED"), "{out}");
    let (_, out, _) = run(&["status", cfg, db]);
    assert!(out.contains("consecutive failures: 1"), "{out}");
}

#[test]
fn bad_usage_and_bad_config_are_reported() {
    assert_eq!(run(&[]).0, 2);
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.toml");
    std::fs::write(&bad, "[source]\nid = \"nope\"\n").unwrap();
    let (code, _, err) = run(&[
        "run-once",
        bad.to_str().unwrap(),
        dir.path().join("x.db").to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("error"), "{err}");
    assert_eq!(
        run(&["bogus", bad.to_str().unwrap(), "x.db"]).0,
        1,
        "config is validated before the command is known to be valid"
    );
}

#[test]
fn status_of_an_external_source_lists_its_topics_without_using_the_network() {
    let mut e = provider::Ext::new();
    let toml = "[source]\nid = \"src:arxiv\"\ndisplay_name = \"arXiv\"\nlicense = \"CC0-1.0\"\nattribution = \"arXiv\"\n\
                [arxiv]\ntopics_file = \"topics.json\"\nreconcile_hours = 0\n";
    let cfg = e.dir.path().join("arxiv.toml");
    std::fs::write(&cfg, toml).unwrap();
    let engine = e.engine_from(toml, "w");
    e.run(&engine);
    let (code, out, err) = run(&["status", cfg.to_str().unwrap(), e.db.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    for needle in ["src:arxiv", "topic-a complete", "topic-b complete"] {
        assert!(out.contains(needle), "missing `{needle}` in:\n{out}");
    }
}
