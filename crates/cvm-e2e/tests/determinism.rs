//! Aynı Git geçmişi → bayt düzeyinde aynı depo. Yeniden başlatma hiçbir şeyi değiştirmez.

mod common;
use common::*;
use cvm_sync::RunStatus;

fn run_history(env: &mut Env) {
    type Step = Box<dyn Fn(&Remote)>;
    let steps: Vec<Step> = vec![
        Box::new(|r| {
            seed_cassandra_like(r);
        }),
        Box::new(|r| {
            r.write(
                "docs/hypotheses/027-context-utilization.md",
                "# Hypothesis 027\n\nRevised wording.\n",
            );
            r.commit("edit");
        }),
        Box::new(|r| {
            r.mv(
                "docs/hypotheses/027-context-utilization.md",
                "docs/hypotheses/027-renamed.md",
            );
            r.commit("rename");
        }),
        Box::new(|r| {
            r.remove("docs/decisions/0019-window-limit.md");
            r.commit("delete");
        }),
        Box::new(|r| {
            r.write(
                "experiments/tiny_language_lab/RESULTS.md",
                &RESULTS_V1.replace("baseline numbers", "baseline numbers\nmore"),
            );
            r.commit("grow stage 61");
        }),
        Box::new(|r| {
            r.write("src/main.rs", "fn main() { println!(); }\n");
            r.commit("out of scope");
        }),
    ];
    for step in steps {
        step(&env.remote);
        let rep = env.engine().run_once(&mut env.writer).unwrap();
        assert!(!matches!(rep.status, RunStatus::Failed(_)), "{rep:?}");
        env.advance(3600);
    }
}

#[test]
fn the_same_git_history_produces_byte_identical_stores_in_independent_runs() {
    let mut a = Env::new();
    let mut b = Env::new();
    run_history(&mut a);
    run_history(&mut b);
    assert_eq!(
        a.remote.head(),
        b.remote.head(),
        "the two histories must be commit-for-commit identical"
    );

    let (da, db) = (dump(&a.db_path), dump(&b.db_path));
    assert!(
        da.iter().filter(|l| l.starts_with("publication:")).count() >= 4,
        "the history really produced several publications"
    );
    assert!(
        da.iter().any(|l| l.starts_with("location:"))
            && da.iter().any(|l| l.starts_with("member:"))
    );
    assert_eq!(
        da, db,
        "two independent runs of the same history must produce identical stores"
    );
}

#[test]
fn restarting_the_process_changes_nothing_but_records_the_new_check() {
    let mut env = Env::new();
    run_history(&mut env);
    let before = dump(&env.db_path);

    // "Süreç yeniden başlar": yeni bir Writer, yeni bir motor, aynı veritabanı dosyası.
    let mut reopened = cvm_store::Writer::open(&env.db_path).unwrap();
    let rep = env.engine().run_once(&mut reopened).unwrap();
    assert_eq!(rep.status, RunStatus::NoChange);

    let after = dump(&env.db_path);
    let strip = |d: &[String]| {
        d.iter()
            .filter(|l| !l.starts_with("run:"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        strip(&before),
        strip(&after),
        "no revision, location, member or publication may change"
    );
    let runs = |d: &[String]| d.iter().filter(|l| l.starts_with("run:")).count();
    assert_eq!(
        runs(&after),
        runs(&before) + 1,
        "exactly one new run record"
    );
    assert!(reopened.verify().unwrap().is_empty());
}
