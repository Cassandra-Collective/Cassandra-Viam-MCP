//! OAI-PMH `arXivRaw` yanıtları: sürüm geçmişi, geri çekilme ve kayıt tarihleri.

use crate::arxiv::atom::ArxivId;
use crate::text::{one_line, xml};
use crate::time::parse_http_date;
use crate::{Result, SyncError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: ArxivId,
    /// Kaydın arXiv'de değiştiği GÜN. Yayın tarihi değildir.
    pub datestamp: String,
    /// Son sürüm numarası; silinmiş kayıtta 0.
    pub version: u32,
    /// Son sürümün tarihi.
    pub version_date: Option<String>,
    pub withdrawn: bool,
    pub comment: Option<String>,
    pub title: String,
    pub summary: String,
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Page {
    pub records: Vec<Record>,
    pub rejected: Vec<(String, String)>,
    pub next_token: Option<String>,
}

pub fn parse(text: &str) -> Result<Page> {
    let bad = |m: String| SyncError::Provider(format!("arxiv oai: {m}"));
    let doc = xml(text, "arxiv oai")?;
    let root = doc.root_element();
    if root.tag_name().name() != "OAI-PMH" {
        return Err(bad("root element is not <OAI-PMH>".into()));
    }
    if let Some(e) = root.children().find(|c| c.tag_name().name() == "error") {
        return match e.attribute("code") {
            Some("noRecordsMatch" | "idDoesNotExist") => Ok(Page::default()),
            code => Err(bad(format!(
                "{}: {}",
                code.unwrap_or("error"),
                one_line(e.text().unwrap_or_default())
            ))),
        };
    }
    let Some(list) = root
        .children()
        .find(|c| matches!(c.tag_name().name(), "ListRecords" | "GetRecord"))
    else {
        return Err(bad("neither records nor an error".into()));
    };
    let mut page = Page::default();
    for node in list.children() {
        match node.tag_name().name() {
            "record" => match record(node) {
                Ok(r) => page.records.push(r),
                Err((id, why)) => page.rejected.push((id, why)),
            },
            "resumptionToken" => {
                page.next_token = node
                    .text()
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty());
            }
            _ => {}
        }
    }
    Ok(page)
}

fn record(node: roxmltree::Node<'_, '_>) -> std::result::Result<Record, (String, String)> {
    fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
        n.children().find(|c| c.tag_name().name() == name)
    }
    fn text(n: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
        child(n, name)
            .and_then(|c| c.text())
            .map(one_line)
            .filter(|t| !t.is_empty())
    }
    let fail = |id: &str, why: &str| (id.to_owned(), why.to_owned());
    let header = child(node, "header").ok_or_else(|| fail("?", "missing header"))?;
    let oai_id = text(header, "identifier").unwrap_or_default();
    let id = oai_id
        .strip_prefix("oai:arXiv.org:")
        .and_then(ArxivId::parse)
        .ok_or_else(|| fail(&oai_id, "unrecognised identifier"))?;
    let datestamp = text(header, "datestamp")
        .filter(|d| cvm_store::validate_utc(&format!("{d}T00:00:00Z")).is_ok())
        .ok_or_else(|| fail(&oai_id, "bad datestamp"))?;
    if header.attribute("status") == Some("deleted") {
        return Ok(Record {
            id,
            datestamp,
            version: 0,
            version_date: None,
            withdrawn: true,
            comment: None,
            title: String::new(),
            summary: String::new(),
            categories: vec![],
        });
    }
    let raw = child(node, "metadata")
        .and_then(|m| child(m, "arXivRaw"))
        .ok_or_else(|| fail(&oai_id, "missing arXivRaw metadata"))?;
    let (version, last) = raw
        .children()
        .filter(|c| c.tag_name().name() == "version")
        .filter_map(|v| {
            let n: u32 = v.attribute("version")?.strip_prefix('v')?.parse().ok()?;
            Some((n, v))
        })
        .max_by_key(|(n, _)| *n)
        .ok_or_else(|| fail(&oai_id, "no versions"))?;
    Ok(Record {
        id,
        datestamp,
        version,
        version_date: text(last, "date").and_then(|d| parse_http_date(&d)),
        // Geri çekilen sürümün dosyası yoktur: kaynak türü `I`, boyutu 0.
        withdrawn: text(last, "source_type").is_some_and(|t| t.contains('I'))
            && text(last, "size").is_some_and(|s| s == "0kb"),
        comment: text(raw, "comments"),
        title: text(raw, "title").unwrap_or_default(),
        summary: text(raw, "abstract").unwrap_or_default(),
        categories: text(raw, "categories")
            .unwrap_or_default()
            .split(' ')
            .map(str::to_owned)
            .collect(),
    })
}
