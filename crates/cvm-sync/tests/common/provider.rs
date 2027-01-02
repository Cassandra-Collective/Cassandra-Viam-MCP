#![allow(dead_code)]
//! Bellekte çalışan sahte arXiv ve GitHub. Gerçek sağlayıcıların gözlenen davranışını taklit eder: tarih pencereli ve
//! sıralı arama, `id_list`, OAI sayfaları, `Link` sayfalama, ETag / 304. Her istek saatle birlikte kaydedilir.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use cvm_store::{Reader, Writer};
use cvm_sync::http::{HttpError, Limits, RawResponse, Transport};
use cvm_sync::time::{parse_epoch, Clock, ManualClock};
use cvm_sync::{ExternalEngine, SourceConfig, SyncReport};

pub type Reply = Result<RawResponse, HttpError>;

pub fn ok(body: impl Into<Vec<u8>>) -> RawResponse {
    RawResponse {
        status: 200,
        headers: vec![],
        body: body.into(),
    }
}
pub fn status(code: u16, headers: &[(&str, &str)]) -> RawResponse {
    RawResponse {
        status: code,
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        body: vec![],
    }
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub at: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct P {
    pub id: String,
    pub version: u32,
    pub title: String,
    pub summary: String,
    pub comment: String,
    pub updated: String,
    pub published: String,
    /// Aramanın bu makaleyi döndürdüğü konular (ilk anahtar sözcükleriyle eşleşir).
    pub topics: Vec<&'static str>,
    pub datestamp: String,
    pub withdrawn: bool,
    pub deleted: bool,
    /// Yalnızca OAI'de görünür (arama dizini geride).
    pub hidden: bool,
}

pub fn paper(id: &str, updated: &str, topics: &[&'static str]) -> P {
    P {
        id: id.into(),
        version: 1,
        title: format!("Paper {id}"),
        summary: format!("Abstract of {id} about alpha topics."),
        comment: String::new(),
        updated: updated.into(),
        published: updated.into(),
        topics: topics.to_vec(),
        datestamp: updated[..10].into(),
        withdrawn: false,
        deleted: false,
        hidden: false,
    }
}

#[derive(Debug, Clone)]
pub struct Rel {
    pub id: u64,
    pub tag: String,
    pub name: String,
    pub body: String,
    pub prerelease: bool,
    pub draft: bool,
    pub at: String,
    pub url: Option<String>,
    /// Listede yok ama tek tek sorulunca var.
    pub unlisted: bool,
}

pub fn rel(id: u64, tag: &str, at: &str) -> Rel {
    Rel {
        id,
        tag: tag.into(),
        name: tag.into(),
        body: format!("Notes for {tag}."),
        prerelease: false,
        draft: false,
        at: at.into(),
        url: None,
        unlisted: false,
    }
}

#[derive(Default)]
pub struct World {
    pub papers: Vec<P>,
    pub releases: Vec<Rel>,
    pub tags: BTreeMap<String, String>,
    pub per_page: usize,
    pub oai_page: usize,
    /// Sıradaki cevapları ezer: (adreste geçen parça, cevap). Eşleşince bir kez kullanılır.
    pub script: Vec<(String, Reply)>,
    /// Hep geçerli ezme.
    pub always: Vec<(String, Reply)>,
    pub log: Vec<Seen>,
    /// Her isteğin süresi (saniye).
    pub latency: i64,
}

pub struct Fake {
    pub world: Mutex<World>,
    pub clock: Arc<ManualClock>,
}

fn param(url: &str, name: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    let raw = q.split('&').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k == name).then_some(v)
    })?;
    let b = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&raw[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(String::from_utf8(out).unwrap())
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn atom_feed(total: usize, papers: &[&P]) -> String {
    let mut out = format!(
        "<?xml version='1.0' encoding='UTF-8'?>\n<feed xmlns:opensearch=\"http://a9.com/-/spec/opensearch/1.1/\" \
         xmlns:arxiv=\"http://arxiv.org/schemas/atom\" xmlns=\"http://www.w3.org/2005/Atom\">\
         <opensearch:totalResults>{total}</opensearch:totalResults>"
    );
    for p in papers {
        out.push_str(&format!(
            "<entry><id>http://arxiv.org/abs/{}v{}</id><title>{}</title><updated>{}</updated><published>{}</published>\
             <summary>{}</summary><category term=\"cs.LG\"/><category term=\"cs.CL\"/>{}\
             <arxiv:primary_category term=\"cs.CL\"/><author><name>Ada Example</name></author></entry>",
            p.id,
            p.version,
            esc(&p.title),
            p.updated,
            p.published,
            esc(&p.summary),
            if p.comment.is_empty() {
                String::new()
            } else {
                format!("<arxiv:comment>{}</arxiv:comment>", esc(&p.comment))
            },
        ));
    }
    out.push_str("</feed>");
    out
}

fn http_date(ts: &str) -> String {
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "Mon, {} {} {} {} GMT",
        &ts[8..10],
        months[ts[5..7].parse::<usize>().unwrap() - 1],
        &ts[..4],
        &ts[11..19]
    )
}

fn oai_record(p: &P) -> String {
    if p.deleted {
        return format!(
            "<record><header status=\"deleted\"><identifier>oai:arXiv.org:{}</identifier><datestamp>{}</datestamp></header></record>",
            p.id, p.datestamp
        );
    }
    let versions: String = (1..=p.version)
        .map(|v| {
            let last = v == p.version;
            format!(
                "<version version=\"v{v}\"><date>{}</date><size>{}</size>{}</version>",
                http_date(if last { &p.updated } else { &p.published }),
                if last && p.withdrawn { "0kb" } else { "10kb" },
                if last && p.withdrawn {
                    "<source_type>I</source_type>"
                } else {
                    ""
                }
            )
        })
        .collect();
    format!(
        "<record><header><identifier>oai:arXiv.org:{id}</identifier><datestamp>{ds}</datestamp></header><metadata>\
         <arXivRaw xmlns=\"http://arxiv.org/OAI/arXivRaw/\"><id>{id}</id>{versions}<title>{title}</title>\
         <categories>cs.CL cs.LG</categories><comments>{comment}</comments><abstract>{summary}</abstract></arXivRaw></metadata></record>",
        id = p.id,
        ds = p.datestamp,
        title = esc(&p.title),
        comment = esc(&p.comment),
        summary = esc(&p.summary),
    )
}

pub fn oai(body: &str) -> String {
    format!("<?xml version=\"1.0\"?><OAI-PMH xmlns=\"http://www.openarchives.org/OAI/2.0/\">{body}</OAI-PMH>")
}

fn etag(s: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    format!("W/\"{:x}\"", h.finish())
}

impl World {
    fn answer(&mut self, url: &str, headers: &[(&str, String)]) -> Reply {
        if let Some(i) = self.script.iter().position(|(k, _)| url.contains(k)) {
            return self.script.remove(i).1;
        }
        if let Some((_, r)) = self.always.iter().find(|(k, _)| url.contains(k)) {
            return r.clone();
        }
        if url.starts_with("https://export.arxiv.org/api/query?") {
            Ok(ok(self.search(url)))
        } else if url.starts_with("https://oaipmh.arxiv.org/oai?") {
            Ok(ok(self.oai(url)))
        } else if let Some(rest) = url.strip_prefix("https://api.github.com/repos/o/r/") {
            Ok(self.github(url, rest, headers))
        } else {
            panic!("unexpected request: {url}")
        }
    }

    fn search(&self, url: &str) -> String {
        if let Some(ids) = param(url, "id_list") {
            let ids: Vec<&str> = ids.split(',').collect();
            let found: Vec<&P> = self
                .papers
                .iter()
                .filter(|p| ids.contains(&p.id.as_str()))
                .collect();
            return atom_feed(found.len(), &found);
        }
        let q = param(url, "search_query").unwrap();
        assert_eq!(param(url, "sortBy").unwrap(), "lastUpdatedDate");
        assert_eq!(param(url, "sortOrder").unwrap(), "ascending");
        // Gerçek sağlayıcı gibi: dışlamadan SONRA yazılan tarih süzgeci etkisizdir.
        let (main, _) = q.split_once(" ANDNOT ").unwrap_or((q.as_str(), ""));
        let window = main
            .split_once("lastUpdatedDate:[")
            .and_then(|(_, w)| w.split_once(']'))
            .and_then(|(w, _)| w.split_once(" TO "));
        let minute = |t: &str| {
            t.chars()
                .filter(char::is_ascii_digit)
                .take(12)
                .collect::<String>()
        };
        let mut found: Vec<&P> = self
            .papers
            .iter()
            .filter(|p| !p.hidden && !p.deleted)
            .filter(|p| {
                p.topics
                    .iter()
                    .any(|t| main.contains(&format!("ti:\"{t}\"")))
            })
            .filter(|p| {
                window.is_none_or(|(a, b)| {
                    let m = minute(&p.updated);
                    m.as_str() >= a && m.as_str() <= b
                })
            })
            .collect();
        found.sort_by(|a, b| (&a.updated, &a.id).cmp(&(&b.updated, &b.id)));
        let start: usize = param(url, "start").unwrap().parse().unwrap();
        let max: usize = param(url, "max_results").unwrap().parse().unwrap();
        let page: Vec<&P> = found.iter().skip(start).take(max).copied().collect();
        atom_feed(found.len(), &page)
    }

    fn oai(&self, url: &str) -> String {
        if param(url, "verb").unwrap() == "GetRecord" {
            let id = param(url, "identifier").unwrap();
            let id = id.strip_prefix("oai:arXiv.org:").unwrap();
            return match self.papers.iter().find(|p| p.id == id) {
                Some(p) => oai(&format!("<GetRecord>{}</GetRecord>", oai_record(p))),
                None => oai("<error code=\"idDoesNotExist\">no</error>"),
            };
        }
        let (from, until, skip) = match param(url, "resumptionToken") {
            Some(t) => {
                let v: Vec<&str> = t.split('|').collect();
                (
                    v[0].to_owned(),
                    v[1].to_owned(),
                    v[2].parse::<usize>().unwrap(),
                )
            }
            None => (param(url, "from").unwrap(), param(url, "until").unwrap(), 0),
        };
        assert!(from <= until, "{from} {until}");
        let found: Vec<&P> = self
            .papers
            .iter()
            .filter(|p| p.datestamp >= from && p.datestamp <= until)
            .collect();
        if found.is_empty() {
            return oai("<error code=\"noRecordsMatch\">none</error>");
        }
        let n = if self.oai_page == 0 {
            1000
        } else {
            self.oai_page
        };
        let mut body: String = found
            .iter()
            .skip(skip)
            .take(n)
            .map(|p| oai_record(p))
            .collect();
        if skip + n < found.len() {
            body.push_str(&format!(
                "<resumptionToken>{from}|{until}|{}</resumptionToken>",
                skip + n
            ));
        }
        oai(&format!("<ListRecords>{body}</ListRecords>"))
    }

    fn release_json(r: &Rel) -> serde_json::Value {
        serde_json::json!({
            "id": r.id, "tag_name": r.tag, "name": r.name, "body": r.body,
            "html_url": r.url.clone().unwrap_or(format!("https://github.com/o/r/releases/tag/{}", r.tag)),
            "target_commitish": "main", "draft": r.draft, "prerelease": r.prerelease, "immutable": false,
            "created_at": r.at, "updated_at": r.at, "published_at": r.at
        })
    }

    fn github(&self, url: &str, rest: &str, headers: &[(&str, String)]) -> RawResponse {
        let path = rest.split('?').next().unwrap();
        if let Some(id) = path.strip_prefix("releases/") {
            let id: u64 = id.parse().unwrap();
            return match self.releases.iter().find(|r| r.id == id) {
                Some(r) => ok(Self::release_json(r).to_string()),
                None => status(404, &[]),
            };
        }
        let items: Vec<serde_json::Value> = match path {
            "releases" => self
                .releases
                .iter()
                .filter(|r| !r.unlisted)
                .map(Self::release_json)
                .collect(),
            "tags" => self
                .tags
                .iter()
                .rev()
                .map(|(n, sha)| serde_json::json!({"name": n, "commit": {"sha": sha}}))
                .collect(),
            other => panic!("unexpected path {other}"),
        };
        let n = if self.per_page == 0 {
            100
        } else {
            self.per_page
        };
        let page: usize = param(url, "page").map_or(1, |p| p.parse().unwrap());
        let chunk: Vec<_> = items.iter().skip((page - 1) * n).take(n).collect();
        let body = serde_json::to_string(&chunk).unwrap();
        let tag = etag(&body);
        let mut hs = vec![("etag".to_owned(), tag.clone())];
        if page * n < items.len() {
            hs.push((
                "link".to_owned(),
                format!(
                    "<https://api.github.com/repos/o/r/{path}?per_page=100&page={}>; rel=\"next\"",
                    page + 1
                ),
            ));
        }
        let same = headers
            .iter()
            .any(|(k, v)| *k == "if-none-match" && *v == tag);
        RawResponse {
            status: if same { 304 } else { 200 },
            headers: hs,
            body: if same { vec![] } else { body.into_bytes() },
        }
    }
}

impl Transport for Fake {
    fn get(&self, url: &str, headers: &[(&str, String)], limits: &Limits) -> Reply {
        let mut w = self.world.lock().unwrap();
        w.log.push(Seen {
            at: self.clock.now(),
            url: url.to_owned(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        });
        self.clock.advance(w.latency);
        let mut r = w.answer(url, headers)?;
        r.body.truncate(limits.max_bytes as usize + 1);
        Ok(r)
    }
}

/// Bir depo, bir saat ve sahte sağlayıcılar.
pub struct Ext {
    pub dir: tempfile::TempDir,
    pub db: std::path::PathBuf,
    pub writer: Writer,
    pub clock: Arc<ManualClock>,
    pub fake: Arc<Fake>,
}

pub const NOW: &str = "2026-12-30T12:00:00Z";

/// İki konulu küçük katalog. Anahtar sözcükler makale metinlerinde de geçer (`alpha`, `beta`).
pub fn small_catalog(max_pages: u32) -> String {
    let topic = |id: &str, kw: &str, repos: &[&str]| {
        let q = |n: u32, kind: &str| {
            serde_json::json!({"id": format!("{id}-{n}"), "kind": kind, "text": "t", "expected_answer": "a",
                               "expected_work_ids": ["work:arxiv/2612.00001"]})
        };
        serde_json::json!({
            "id": id, "title": format!("Topic {id}"), "categories": ["cs.CL"], "keywords": [kw], "exclusions": ["banned"],
            "release_repos": repos, "max_pages": max_pages, "questions": [q(1, "single"), q(2, "internal_external")]
        })
    };
    serde_json::json!({"version": 1, "topics": [topic("topic-a", "alpha", &["o/r"]), topic("topic-b", "beta", &[])]})
        .to_string()
}

impl Ext {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("viam.db");
        std::fs::write(dir.path().join("topics.json"), small_catalog(5)).unwrap();
        let clock = Arc::new(ManualClock::new(NOW));
        Ext {
            writer: Writer::open(&db).unwrap(),
            db,
            dir,
            fake: Arc::new(Fake {
                world: Mutex::new(World::default()),
                clock: clock.clone(),
            }),
            clock,
        }
    }

    pub fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.fake.world.lock().unwrap()
    }

    pub fn engine_from(&self, toml: &str, holder: &str) -> ExternalEngine {
        let SourceConfig::External(cfg) = SourceConfig::from_toml(toml, self.dir.path()).unwrap()
        else {
            panic!("external config expected")
        };
        ExternalEngine::new(
            cfg,
            self.fake.clone(),
            self.clock.clone() as Arc<dyn Clock>,
            holder,
        )
        .unwrap()
    }

    /// `extra`: `[arxiv]` bölümüne eklenen satırlar.
    pub fn arxiv(&self, extra: &str) -> ExternalEngine {
        self.engine_from(
            &format!(
                "[source]\nid = \"src:arxiv\"\ndisplay_name = \"arXiv\"\nlicense = \"CC0-1.0\"\nattribution = \"arXiv\"\n\
                 [arxiv]\ntopics_file = \"topics.json\"\noai_sets = [\"cs\"]\n{extra}\n"
            ),
            "worker-1",
        )
    }

    pub fn github(&self, extra: &str) -> ExternalEngine {
        self.engine_from(
            &format!(
                "[source]\nid = \"src:gh\"\ndisplay_name = \"R releases\"\nlicense = \"MIT\"\nattribution = \"R\"\n\
                 [github_release]\nrepo = \"o/r\"\ntopics_file = \"topics.json\"\nstore_notes = true\n{extra}\n"
            ),
            "worker-1",
        )
    }

    pub fn run(&mut self, e: &ExternalEngine) -> SyncReport {
        e.run_once(&mut self.writer).unwrap()
    }

    pub fn reader(&self) -> Reader {
        Reader::open(&self.db).unwrap()
    }

    /// Son çağrıdan bu yana yapılan istekler.
    pub fn take_log(&self) -> Vec<Seen> {
        std::mem::take(&mut self.world().log)
    }

    /// Güncel yayın: work → (sürüm etiketi, başlık).
    pub fn current(&self) -> BTreeMap<String, (String, String)> {
        let r = self.reader();
        let Some(p) = r.current_publication().unwrap() else {
            return BTreeMap::new();
        };
        r.members(p.id, &cvm_core::search::Scope::SharedOnly)
            .unwrap()
            .into_iter()
            .map(|(w, rev)| {
                let s = r
                    .revision(&rev, &cvm_core::search::Scope::SharedOnly)
                    .unwrap()
                    .unwrap();
                (
                    w.to_string(),
                    (s.version_label.unwrap_or_default(), s.title),
                )
            })
            .collect()
    }

    pub fn count(&self, sql: &str) -> i64 {
        self.writer.raw().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Ardışık istekler arasındaki en küçük boşluk (saniye).
    pub fn smallest_gap(log: &[Seen]) -> i64 {
        log.windows(2)
            .map(|w| parse_epoch(&w[1].at).unwrap() - parse_epoch(&w[0].at).unwrap())
            .min()
            .unwrap_or(i64::MAX)
    }
}
