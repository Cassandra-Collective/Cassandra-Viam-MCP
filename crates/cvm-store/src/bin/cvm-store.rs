//! Bakım CLI'ı: migration, fixture aktarımı, FTS yeniden inşası, bütünlük denetimi, arama.
//!
//!   cvm-store migrate <db>
//!   cvm-store import-fixture <db> [corpus.json]
//!   cvm-store rebuild-fts <db>
//!   cvm-store check <db>                       (çıkış kodu 1 = sorun var)
//!   cvm-store stats <db>
//!   cvm-store search <db> <sorgu...> [--project <ad>] [--limit N]

use std::process::ExitCode;

use cvm_core::fixtures::Corpus;
use cvm_core::search::Scope;
use cvm_store::{import::import_corpus, Reader, Writer};

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  cvm-store migrate <db>\n  cvm-store import-fixture <db> [corpus.json]\n  \
         cvm-store rebuild-fts <db>\n  cvm-store check <db>\n  cvm-store stats <db>\n  \
         cvm-store search <db> <query...> [--project <name>] [--limit N]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn run() -> anyhow::Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(cmd), Some(db)) = (args.first(), args.get(1)) else {
        return Ok(usage());
    };
    match cmd.as_str() {
        "migrate" => {
            let _ = Writer::open(db)?;
            let r = Reader::open(db)?;
            println!("ok: schema v{}", cvm_store::migrate::LATEST_VERSION);
            println!("{:?}", r.counts()?);
        }
        "import-fixture" => {
            let corpus = match args.get(2) {
                Some(path) => Corpus::from_json(&std::fs::read_to_string(path)?)
                    .map_err(anyhow::Error::msg)?,
                None => Corpus::load_embedded().map_err(anyhow::Error::msg)?,
            };
            let mut w = Writer::open(db)?;
            let report = import_corpus(&mut w, &corpus)?;
            println!("{report:#?}");
        }
        "rebuild-fts" => {
            let mut w = Writer::open(db)?;
            w.rebuild_fts()?;
            let problems = w.verify()?;
            if problems.is_empty() {
                println!("fts rebuilt; store verified");
            } else {
                for p in &problems {
                    eprintln!("PROBLEM: {p}");
                }
                return Ok(ExitCode::from(1));
            }
        }
        "check" => {
            let mut w = Writer::open(db)?;
            let problems = w.verify()?;
            if problems.is_empty() {
                println!("ok");
            } else {
                for p in &problems {
                    eprintln!("PROBLEM: {p}");
                }
                return Ok(ExitCode::from(1));
            }
        }
        "stats" => {
            let r = Reader::open(db)?;
            println!("{:#?}", r.counts()?);
            println!("current publication: {:?}", r.current_publication()?);
        }
        "search" => {
            let mut words = Vec::new();
            let mut project = None;
            let mut limit = 5usize;
            let mut it = args[2..].iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--project" => project = it.next().cloned(),
                    "--limit" => limit = it.next().and_then(|v| v.parse().ok()).unwrap_or(5),
                    other => words.push(other.to_owned()),
                }
            }
            let scope = project.map(Scope::Project).unwrap_or(Scope::SharedOnly);
            let r = Reader::open(db)?;
            let Some(publication) = r.current_publication()? else {
                println!("no publication yet");
                return Ok(ExitCode::SUCCESS);
            };
            for hit in r.search(publication.id, &scope, &words.join(" "), limit)? {
                println!(
                    "{:>8.3}  {}  {}",
                    hit.bm25, hit.revision.work_id, hit.revision.title
                );
            }
        }
        _ => return Ok(usage()),
    }
    Ok(ExitCode::SUCCESS)
}
