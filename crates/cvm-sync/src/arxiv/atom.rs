//! arXiv arama API'si (Atom) yanıtlarının ayrıştırılması.

use crate::text::{one_line, xml};
use crate::{Result, SyncError};

/// Sürümden bağımsız arXiv kimliği (`2610.22174` ya da eski biçim `cs/9901001`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ArxivId(String);

impl ArxivId {
    pub fn parse(s: &str) -> Option<Self> {
        let digits = |p: &str, n: std::ops::RangeInclusive<usize>| {
            n.contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())
        };
        let ok = if let Some((archive, number)) = s.split_once('/') {
            digits(number, 7..=7)
                && (2..=20).contains(&archive.len())
                && archive
                    .bytes()
                    .all(|b| b.is_ascii_alphabetic() || matches!(b, b'-' | b'.'))
        } else {
            s.split_once('.')
                .is_some_and(|(a, b)| digits(a, 4..=4) && digits(b, 4..=5))
        };
        ok.then(|| Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Work kimliğinin yerel parçası.
    pub fn slug(&self) -> String {
        self.0.replace('/', "-").to_ascii_lowercase()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paper {
    pub id: ArxivId,
    pub version: u32,
    pub title: String,
    pub summary: String,
    pub authors: Vec<String>,
    /// İlki birincil kategoridir.
    pub categories: Vec<String>,
    pub comment: Option<String>,
    /// İlk sürümün tarihi.
    pub published: String,
    /// Bu sürümün tarihi.
    pub updated: String,
}

impl Paper {
    /// Atom, geri çekilmeyi ayrı bir alanla bildirmez; yalnızca yorumda yazar. Bu bir KANIT değil, arXivRaw
    /// kaydına bakmayı gerektiren bir ipucudur.
    pub fn withdrawal_hint(&self) -> bool {
        self.comment
            .as_deref()
            .is_some_and(|c| c.to_lowercase().contains("withdraw"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Feed {
    pub total: usize,
    pub papers: Vec<Paper>,
    /// Ayrıştırılamayan kayıtlar (kimlik ya da konum, neden).
    pub rejected: Vec<(String, String)>,
}

impl Feed {
    pub fn entries(&self) -> usize {
        self.papers.len() + self.rejected.len()
    }
}

/// `http://arxiv.org/abs/2610.22174v2` → (`2610.22174`, 2)
fn parse_abs(url: &str) -> Option<(ArxivId, u32)> {
    let rest = url
        .strip_prefix("http://arxiv.org/abs/")
        .or_else(|| url.strip_prefix("https://arxiv.org/abs/"))?;
    let (id, version) = rest.rsplit_once('v')?;
    let version: u32 = version.parse().ok().filter(|v| *v > 0)?;
    Some((ArxivId::parse(id)?, version))
}

pub fn parse(text: &str) -> Result<Feed> {
    let bad = |m: &str| SyncError::Provider(format!("arxiv atom: {m}"));
    let doc = xml(text, "arxiv atom")?;
    let root = doc.root_element();
    if root.tag_name().name() != "feed" {
        return Err(bad("root element is not <feed>"));
    }
    let child = |n: roxmltree::Node<'_, '_>, name: &str| {
        n.children()
            .find(|c| c.tag_name().name() == name)
            .and_then(|c| c.text())
            .map(one_line)
            .filter(|t| !t.is_empty())
    };
    let total = child(root, "totalResults")
        .and_then(|t| t.parse().ok())
        .ok_or_else(|| bad("missing totalResults"))?;
    let mut feed = Feed {
        total,
        ..Default::default()
    };
    for (i, e) in root
        .children()
        .filter(|c| c.tag_name().name() == "entry")
        .enumerate()
    {
        let id = child(e, "id").unwrap_or_default();
        // Hata yanıtı da geçerli bir Atom akışıdır; "sonuç yok" sanılmamalıdır.
        if id.contains("/api/errors") {
            return Err(bad(&format!(
                "provider error: {}",
                child(e, "summary").unwrap_or_default()
            )));
        }
        match entry(e, &id, &child) {
            Ok(p) => feed.papers.push(p),
            Err(why) => feed.rejected.push((
                if id.is_empty() {
                    format!("entry {i}")
                } else {
                    id
                },
                why,
            )),
        }
    }
    Ok(feed)
}

fn entry(
    e: roxmltree::Node<'_, '_>,
    id: &str,
    child: &impl Fn(roxmltree::Node<'_, '_>, &str) -> Option<String>,
) -> std::result::Result<Paper, String> {
    let (id, version) = parse_abs(id).ok_or("unrecognised arXiv id")?;
    let need = |name: &str| child(e, name).ok_or_else(|| format!("missing {name}"));
    let time = |name: &str| {
        let t = need(name)?;
        cvm_store::validate_utc(&t).map_err(|_| format!("bad {name} `{t}`"))?;
        Ok::<_, String>(t)
    };
    let term = |n: roxmltree::Node<'_, '_>| n.attribute("term").map(str::to_owned);
    let mut categories: Vec<String> = e
        .children()
        .filter(|c| c.tag_name().name() == "category")
        .filter_map(term)
        .collect();
    if let Some(primary) = e
        .children()
        .find(|c| c.tag_name().name() == "primary_category")
        .and_then(term)
    {
        categories.retain(|c| *c != primary);
        categories.sort();
        categories.insert(0, primary);
    }
    Ok(Paper {
        id,
        version,
        title: need("title")?,
        summary: need("summary")?,
        authors: e
            .children()
            .filter(|c| c.tag_name().name() == "author")
            .filter_map(|a| child(a, "name"))
            .collect(),
        categories,
        comment: child(e, "comment"),
        published: time("published")?,
        updated: time("updated")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_in_both_formats_are_recognised_and_junk_is_not() {
        for (id, slug) in [
            ("2610.22174", "2610.22174"),
            ("0704.0001", "0704.0001"),
            ("cs/9901001", "cs-9901001"),
            ("math.GT/0309136", "math.gt-0309136"),
        ] {
            assert_eq!(ArxivId::parse(id).unwrap().slug(), slug);
        }
        for bad in [
            "",
            "2610",
            "2610.1",
            "2610.123456",
            "26x0.22174",
            "../etc/1234567",
            "a b/1234567",
            "2610.22174v2",
        ] {
            assert!(ArxivId::parse(bad).is_none(), "{bad}");
        }
        let (id, v) = parse_abs("http://arxiv.org/abs/cs/9901001v12").unwrap();
        assert_eq!((id.as_str(), v), ("cs/9901001", 12));
        for bad in [
            "http://arxiv.org/abs/2610.22174",
            "http://arxiv.org/abs/2610.22174v0",
            "http://evil.example/abs/2610.22174v1",
        ] {
            assert!(parse_abs(bad).is_none(), "{bad}");
        }
    }
}
