//! M4, uçtan uca: gerçek katalog + depoyla gelen örnek yapılandırmalar + kaydedilmiş sağlayıcı verisi + iç belgeler,
//! tek bir depoda; cevaplar M3 sorgu servisinden okunur.

mod common;
use common::*;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cvm_core::catalog::WatchCatalog;
use cvm_core::envelope::{Freshness, Status, WorkKind};
use cvm_core::search::Scope;
use cvm_query::{
    ErrorCode, ItemRequest, PublicationStatus, SearchRequest, SearchResponse, Service,
    StatusRequest,
};
use cvm_sync::http::{HttpError, Limits, RawResponse, Transport};
use cvm_sync::time::Clock;
use cvm_sync::{ExternalEngine, RunStatus, SourceConfig};
use serde_json::{json, Value};

const NOW: &str = "2026-12-31T00:30:00Z";
const WITHDRAWN: &str = "2612.44591";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn catalog() -> WatchCatalog {
    let text = std::fs::read_to_string(root().join("config/watch-topics.json")).unwrap();
    WatchCatalog::from_json(&text).unwrap()
}

/// Kaydedilmiş cevapları veren sağlayıcı. `edits`: arXiv cevaplarında metin değişiklikleri.
#[derive(Default)]
struct Recorded {
    edits: Mutex<Vec<(String, String)>>,
    oai: Mutex<Option<String>>,
    down: Mutex<bool>,
}

/// Sağlayıcı gibi: istenen pencereden eski kayıtlar dönmez.
fn since(feed: &str, url: &str) -> String {
    let (_, w) = url.split_once("lastUpdatedDate%3A%5B").expect("a window");
    let from = &w[..12];
    let (head, rest) = feed.split_at(feed.find("<entry>").unwrap());
    let kept: Vec<&str> = rest
        .split_inclusive("</entry>")
        .filter(|e| e.contains("<entry>"))
        .filter(|e| {
            let u = e.split_once("<updated>").unwrap().1;
            let digits: String = u.chars().filter(char::is_ascii_digit).take(12).collect();
            digits.as_str() >= from
        })
        .collect();
    let head = head.replace("totalResults>3<", &format!("totalResults>{}<", kept.len()));
    format!("{head}{}</feed>", kept.concat())
}

impl Transport for Recorded {
    fn get(
        &self,
        url: &str,
        _headers: &[(&str, String)],
        _limits: &Limits,
    ) -> Result<RawResponse, HttpError> {
        if *self.down.lock().unwrap() {
            return Err(HttpError::Network("connection refused".into()));
        }
        let ok = |body: String| {
            Ok(RawResponse {
                status: 200,
                headers: vec![],
                body: body.into_bytes(),
            })
        };
        if url.starts_with("https://export.arxiv.org/") {
            let topic = catalog()
                .topics
                .into_iter()
                .find(|t| {
                    let kw = t.keywords[0].replace(' ', "%20");
                    url.contains(&format!("ti%3A%22{kw}%22"))
                })
                .expect("a topic query");
            let file = root().join(format!("fixtures/m4/arxiv/{}.xml", topic.id));
            let mut body = std::fs::read_to_string(file).unwrap();
            for (a, b) in self.edits.lock().unwrap().iter() {
                body = body.replace(a, b);
            }
            return ok(since(&body, url));
        }
        if url.starts_with("https://oaipmh.arxiv.org/") {
            let none = "<OAI-PMH xmlns=\"http://www.openarchives.org/OAI/2.0/\"><error code=\"noRecordsMatch\"/></OAI-PMH>";
            return ok(match &*self.oai.lock().unwrap() {
                Some(r) if url.contains("GetRecord") => r.clone(),
                _ => none.to_owned(),
            });
        }
        let rest = url.strip_prefix("https://api.github.com/repos/").unwrap();
        let mut parts = rest.split(['/', '?']);
        let (_, repo, what) = (parts.next(), parts.next().unwrap(), parts.next().unwrap());
        let file = root().join(format!("fixtures/m4/github/{repo}.json"));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        ok(v[what].to_string())
    }
}

struct World {
    lab: Lab,
    _remote: Remote,
    net: Arc<Recorded>,
    arxiv: ExternalEngine,
}

fn engine(lab: &Lab, net: &Arc<Recorded>, file: &str) -> ExternalEngine {
    let SourceConfig::External(cfg) =
        SourceConfig::load(&root().join("config").join(file)).unwrap()
    else {
        panic!("{file} is not an external source")
    };
    ExternalEngine::new(cfg, net.clone(), lab.clock.clone() as Arc<dyn Clock>, "e2e").unwrap()
}

/// İç belgeler + arXiv + üç depo, tek veritabanında.
fn world() -> World {
    let mut lab = Lab::at(NOW);
    let remote = Remote::new();
    let dir = root().join("fixtures/m4/internal/research/hypotheses");
    for f in std::fs::read_dir(dir).unwrap() {
        let p = f.unwrap().path();
        remote.write(
            &format!(
                "research/hypotheses/{}",
                p.file_name().unwrap().to_str().unwrap()
            ),
            &std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n"),
        );
    }
    remote.commit("internal half");
    let git = lab.engine(
        synthetic_cassandra_config(remote.path(), &lab.mirror("internal")),
        "e2e",
    );
    assert_eq!(
        git.run_once(&mut lab.writer).unwrap().status,
        RunStatus::Published
    );
    let net = Arc::new(Recorded::default());
    for f in [
        "github-trl.example.toml",
        "github-torchtitan.example.toml",
        "github-lm-eval.example.toml",
    ] {
        let rep = engine(&lab, &net, f).run_once(&mut lab.writer).unwrap();
        assert_eq!(rep.status, RunStatus::Published, "{f}: {rep:?}");
        assert!(rep.rejections.is_empty(), "{rep:?}");
    }
    let arxiv = engine(&lab, &net, "arxiv.example.toml");
    let rep = arxiv.run_once(&mut lab.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!((rep.revisions_added, rep.rejections.len()), (18, 0));
    World {
        lab,
        _remote: remote,
        net,
        arxiv,
    }
}

impl World {
    fn service(&self) -> Service {
        Service::open(&self.lab.db_path, Scope::SharedOnly)
            .unwrap()
            .at(self.lab.clock.now())
    }
}

fn ask(text: &str, topic: Option<&str>) -> SearchRequest {
    SearchRequest {
        query: text.into(),
        topic: topic.map(Into::into),
        ..Default::default()
    }
}
fn ids(r: &SearchResponse) -> Vec<String> {
    r.results.iter().map(|x| x.work_id.to_string()).collect()
}

/// R2: her konunun en az iki sorusu, en az biri iç ve dış kanıtı birlikte ister. Beklenen kayıtlar ilk 5'tedir.
#[test]
fn every_watch_topic_answers_its_questions_from_the_joint_store() {
    let w = world();
    let s = w.service();
    let mut asked = 0;
    for t in catalog().topics {
        for q in &t.questions {
            let r = s.search(&ask(&q.text, None)).unwrap();
            assert_eq!(r.status, Status::Ok, "{:?}", r.warnings);
            let got = ids(&r);
            for want in &q.expected_work_ids {
                assert!(
                    got[..got.len().min(5)].contains(&want.to_string()),
                    "{}: {want} is not in {got:#?}",
                    q.id
                );
            }
            asked += 1;
            // Dış kanıt her zaman künyesiyle gelir.
            for x in r.results.iter().filter(|x| x.kind != WorkKind::Hypothesis) {
                let c = &x.citations[0];
                assert!(!c.license.is_empty() && !c.attribution.is_empty());
                assert!(c.dates.published_at.is_some(), "{}", x.work_id);
            }
        }
    }
    assert_eq!(asked, 12);
}

#[test]
fn the_topic_filter_returns_only_that_topic_and_says_what_it_left_out() {
    let w = world();
    let s = w.service();
    for t in catalog().topics {
        let r = s
            .search(&SearchRequest {
                limit: Some(20),
                ..ask(&t.questions[0].text, Some(&t.id))
            })
            .unwrap();
        assert!(!r.results.is_empty(), "{}", t.id);
        for x in &r.results {
            assert!(x.topics.contains(&t.id), "{}: {:?}", x.work_id, x.topics);
        }
        assert!(
            r.warnings
                .iter()
                .any(|x| x.contains("not searched") && x.contains("src:cassandra-synthetic")),
            "{:?}",
            r.warnings
        );
        let consulted: Vec<&str> = r
            .coverage
            .sources
            .iter()
            .map(|c| c.source_id.as_str())
            .collect();
        assert!(
            consulted.contains(&"src:arxiv") && !consulted.contains(&"src:cassandra-synthetic")
        );
    }

    let e = s.search(&ask("attention", Some("nope"))).unwrap_err();
    assert_eq!(e.code(), Some(ErrorCode::NotFound));
    assert!(e.to_string().contains("evaluation-and-agents"), "{e}");
    for bad in ["", " ", &"x".repeat(5000)] {
        assert!(s.search(&ask("attention", Some(bad))).is_err());
    }

    // Cursor, üretildiği konuya bağlıdır.
    let one = SearchRequest {
        limit: Some(1),
        ..ask("language model", Some("pretraining"))
    };
    let first = s.search(&one).unwrap();
    let cursor = first.next_cursor.clone().expect("more results");
    let second = s
        .search(&SearchRequest {
            cursor: Some(cursor.clone()),
            ..one.clone()
        })
        .unwrap();
    assert_ne!(ids(&first), ids(&second));
    let e = s
        .search(&SearchRequest {
            cursor: Some(cursor),
            topic: Some("post-training".into()),
            ..one
        })
        .unwrap_err();
    assert_eq!(e.code(), Some(ErrorCode::InvalidCursor));
}

#[test]
fn a_withdrawn_preprint_leaves_search_but_says_why_when_read() {
    let mut w = world();
    let id = format!("work:arxiv/{WITHDRAWN}");
    let before = w.lab.clock.now();
    let question =
        "Which optimizer equalizes gradient scales to separate weak signal from minibatch noise?";
    assert!(ids(&w.service().search(&ask(question, None)).unwrap()).contains(&id));

    w.lab.clock.advance(12 * 3600);
    *w.net.edits.lock().unwrap() = vec![
        (format!("abs/{WITHDRAWN}v1"), format!("abs/{WITHDRAWN}v2")),
        (
            "<title>AdaPolar: Noise-Aware Polar Optimization for Deep Learning</title>".into(),
            "<title>AdaPolar: Noise-Aware Polar Optimization for Deep Learning</title><arxiv:comment>This paper has been withdrawn: Theorem 2 is wrong</arxiv:comment>".into(),
        ),
    ];
    *w.net.oai.lock().unwrap() = Some(format!(
        "<OAI-PMH xmlns=\"http://www.openarchives.org/OAI/2.0/\"><GetRecord><record><header>\
         <identifier>oai:arXiv.org:{WITHDRAWN}</identifier><datestamp>2026-12-31</datestamp></header><metadata>\
         <arXivRaw xmlns=\"http://arxiv.org/OAI/arXivRaw/\"><id>{WITHDRAWN}</id>\
         <version version=\"v1\"><date>Mon, 28 Dec 2026 10:10:20 GMT</date><size>900kb</size></version>\
         <version version=\"v2\"><date>Thu, 31 Dec 2026 09:00:00 GMT</date><size>0kb</size><source_type>I</source_type></version>\
         <title>AdaPolar</title><categories>cs.LG cs.AI</categories><comments>This paper has been withdrawn: Theorem 2 is wrong</comments>\
         <abstract>x</abstract></arXivRaw></metadata></record></GetRecord></OAI-PMH>"
    ));
    let rep = w.arxiv.run_once(&mut w.lab.writer).unwrap();
    assert_eq!((rep.works_withdrawn, rep.works_retired), (1, 1), "{rep:?}");

    let s = w.service();
    assert!(!ids(&s.search(&ask(question, None)).unwrap()).contains(&id));
    let item = |as_of: Option<&str>| {
        s.item(&ItemRequest {
            item_id: id.clone(),
            as_of: as_of.map(Into::into),
            ..Default::default()
        })
        .unwrap()
    };
    let now = item(None);
    assert_eq!(now.item.publication_status, PublicationStatus::Withdrawn);
    let why = now.item.withdrawal.expect("reason");
    assert_eq!(why.version.as_deref(), Some("v2"));
    assert!(why.reason.unwrap().contains("Theorem 2"));
    assert!(now
        .warnings
        .iter()
        .any(|x| x.contains("withdrawn at its source")));
    assert!(now.item.content.contains("AdaPolar"), "evidence is kept");

    // O günkü görüntü değişmez.
    let then = item(Some(&before));
    assert!(then.item.withdrawal.is_none());
    assert_ne!(then.item.publication_status, PublicationStatus::Withdrawn);
}

#[test]
fn status_reports_topics_and_an_unreachable_provider_goes_stale_alone() {
    let mut w = world();
    let st = w
        .service()
        .source_status(&StatusRequest::default())
        .unwrap();
    assert_eq!(st.status, Status::Ok, "{:?}", st.warnings);
    let topics = |id: &str| {
        st.sources
            .iter()
            .find(|s| s.source_id.as_str() == id)
            .unwrap()
            .topics
            .iter()
            .map(|t| (t.topic.clone(), t.complete))
            .collect::<Vec<_>>()
    };
    assert_eq!(topics("src:arxiv").len(), 6);
    assert!(topics("src:arxiv").iter().all(|(_, c)| *c));
    assert_eq!(
        topics("src:github-trl"),
        [("post-training".to_owned(), true)]
    );
    assert!(topics("src:cassandra-synthetic").is_empty());

    *w.net.down.lock().unwrap() = true;
    w.lab.clock.advance(40 * 3600);
    let rep = w.arxiv.run_once(&mut w.lab.writer).unwrap();
    assert!(matches!(rep.status, RunStatus::Failed(_)), "{rep:?}");
    let r = w
        .service()
        .search(&ask("sparse attention", Some("llm-architecture")))
        .unwrap();
    assert_eq!(r.status, Status::Stale, "{:?}", r.warnings);
    assert!(
        !r.results.is_empty(),
        "the last good snapshot still answers"
    );
    assert_eq!(r.coverage.sources[0].freshness, Freshness::Stale);
}

/// Tam çıktı belirlenimcidir: aynı kayıtlar iki ayrı depoda aynı içeriği üretir.
#[test]
fn replaying_the_recorded_feeds_into_a_new_store_gives_the_same_content() {
    let (a, b) = (world(), world());
    let revisions = |w: &World| {
        dump(&w.lab.db_path)
            .into_iter()
            .filter(|l| l.starts_with("revision") && !l.contains("cassandra-synthetic"))
            .collect::<Vec<_>>()
    };
    assert_eq!(revisions(&a).len(), 24);
    assert_eq!(revisions(&a), revisions(&b));
}

#[test]
fn recorded_fixtures_carry_no_handles_or_paper_text() {
    for dir in ["arxiv", "github"] {
        for f in std::fs::read_dir(root().join("fixtures/m4").join(dir)).unwrap() {
            let p = f.unwrap().path();
            let text = std::fs::read_to_string(&p).unwrap();
            assert!(text.len() < 20_000, "{}", p.display());
            if dir == "github" {
                let v: Value = serde_json::from_str(&text).unwrap();
                for r in v["releases"].as_array().unwrap() {
                    assert_eq!(r.get("author"), None);
                    assert!(
                        !r["body"].as_str().unwrap().contains('@'),
                        "{}",
                        p.display()
                    );
                }
                assert_ne!(v["tags"], json!([]));
            }
        }
    }
}
