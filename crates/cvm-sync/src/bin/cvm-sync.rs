//! Senkronizasyon CLI'ı. Yapılandırma `[git]`, `[arxiv]` ya da `[github_release]` bölümü taşır.
//!
//!   cvm-sync run-once   <config.toml> <db>                 bir koşu, zamanlamaya bakmadan
//!   cvm-sync run-if-due <config.toml> <db>                 yalnızca zamanı geldiyse (ya da istek varsa)
//!   cvm-sync watch      <config.toml> <db> [--tick-secs N]  döngü: her N saniyede `run-if-due` (varsayılan 30)
//!   cvm-sync status     <config.toml> <db>                 son koşular, cursor, hata serisi, bir sonraki zaman
//!
//! Çıkış kodu: 0 başarı / değişiklik yok / zamanı gelmedi; 1 koşu başarısız ya da hata; 2 kullanım hatası.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use cvm_core::envelope::Visibility;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};
use cvm_sync::schedule::{self, Due};
use cvm_sync::time::{Clock, SystemClock};
use cvm_sync::{Engine, RunStatus, SourceConfig, SyncReport};

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  cvm-sync run-once   <config.toml> <db>\n  cvm-sync run-if-due <config.toml> <db>\n  \
         cvm-sync watch      <config.toml> <db> [--tick-secs N]\n  cvm-sync status     <config.toml> <db>"
    );
    ExitCode::from(2)
}

fn holder() -> String {
    let host = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "host".into());
    format!("{host}:{}", std::process::id())
}

fn print_report(rep: &SyncReport) {
    let status = match &rep.status {
        RunStatus::Published => "PUBLISHED".to_owned(),
        RunStatus::NoChange => "no change".to_owned(),
        RunStatus::Partial => "PARTIAL".to_owned(),
        RunStatus::Failed(m) => format!("FAILED: {m}"),
        RunStatus::LeaseHeld => "lease held by another worker".to_owned(),
    };
    println!("status:      {status}");
    if let Some(c) = &rep.commit {
        println!("commit:      {c}");
    }
    if let Some(p) = rep.publication {
        println!("publication: {p}");
    }
    println!(
        "files:       {} in scope, {} skipped | works: {} mapped, {} new revisions, {} locations updated, {} retired",
        rep.files_in_scope, rep.skipped, rep.works_mapped, rep.revisions_added, rep.locations_updated, rep.works_retired
    );
    if rep.requests > 0 {
        println!(
            "external:    {} http requests | {} withdrawn at the source, {} topic assignments",
            rep.requests, rep.works_withdrawn, rep.topics_assigned
        );
    }
    for w in &rep.warnings {
        println!("warning:     {w}");
    }
    for r in &rep.rejections {
        println!("rejected:    {} ({})", r.path, r.reason);
    }
    if !rep.unmapped.is_empty() {
        println!(
            "unmapped:    {} file(s): {}",
            rep.unmapped.len(),
            rep.unmapped
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

fn exit_for(rep: &SyncReport) -> ExitCode {
    if matches!(rep.status, RunStatus::Failed(_)) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn status(cfg: &SourceConfig, db: &Path) -> anyhow::Result<ExitCode> {
    let reader = Reader::open(db)?;
    let id = cfg.source().source_id()?;
    let stats = reader.sync_stats(&id)?;
    let now = SystemClock.now();
    let scope = match cfg.source().visibility()? {
        Visibility::Shared => Scope::SharedOnly,
        Visibility::Project(p) => Scope::Project(p),
    };
    println!("source:               {id}");
    println!("runs recorded:        {}", stats.runs);
    println!(
        "last attempt:         {}",
        stats.last_attempt_at.as_deref().unwrap_or("never")
    );
    println!("consecutive failures: {}", stats.consecutive_failures);
    println!(
        "last good cursor:     {}",
        stats.last_succeeded_cursor.as_deref().unwrap_or("none")
    );
    match schedule::due(cfg.schedule(), &id, &stats, &now, false)? {
        Due::Yes(reason) => println!("next run:             due now ({reason:?})"),
        Due::No { next_at } => println!("next run:             {next_at}"),
    }
    for c in reader.source_coverage(&scope, &now)? {
        println!(
            "freshness:            {:?} (last complete success: {})",
            c.freshness,
            c.last_successful_refresh.as_deref().unwrap_or("never")
        );
    }
    for t in reader.topic_coverage(&scope)? {
        if t.source_id == id {
            println!(
                "topic:                {} {} (covered to: {})",
                t.topic,
                if t.complete { "complete" } else { "PARTIAL" },
                t.covered_to.as_deref().unwrap_or("never")
            );
        }
    }
    match reader.current_publication()? {
        Some(p) => println!(
            "current publication:  #{} created {} watermark {}",
            p.id, p.created_at, p.watermark
        ),
        None => println!("current publication:  none (cold start)"),
    }
    Ok(ExitCode::SUCCESS)
}

fn run() -> anyhow::Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), Some(cfg_path), Some(db)) = (args.first(), args.get(1), args.get(2)) else {
        return Ok(usage());
    };
    let cfg = SourceConfig::load(Path::new(cfg_path))?;
    if cmd == "status" {
        return status(&cfg, Path::new(db));
    }
    let engine = Engine::new(cfg, Arc::new(SystemClock), holder())?;
    match cmd.as_str() {
        "run-once" => {
            let mut w = Writer::open(db)?;
            let rep = engine.run_once(&mut w)?;
            print_report(&rep);
            Ok(exit_for(&rep))
        }
        "run-if-due" => {
            let mut w = Writer::open(db)?;
            match engine.run_if_due(&mut w)? {
                Some(rep) => {
                    print_report(&rep);
                    Ok(exit_for(&rep))
                }
                None => {
                    println!("not due yet");
                    Ok(ExitCode::SUCCESS)
                }
            }
        }
        "watch" => {
            let mut tick = 30u64;
            let mut it = args[3..].iter();
            while let Some(a) = it.next() {
                if a == "--tick-secs" {
                    tick = it.next().and_then(|v| v.parse().ok()).unwrap_or(30).max(1);
                }
            }
            let mut w = Writer::open(db)?;
            eprintln!(
                "watching {} every {tick}s (Ctrl-C to stop; the lease expires on its own)",
                engine.source_id()
            );
            loop {
                match engine.run_if_due(&mut w) {
                    Ok(Some(rep)) => {
                        println!("--- {} ---", SystemClock.now());
                        print_report(&rep);
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("error: {e}"), // depo hatası: bir sonraki turda yeniden denenir
                }
                std::thread::sleep(Duration::from_secs(tick));
            }
        }
        _ => Ok(usage()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(1)
        }
    }
}
