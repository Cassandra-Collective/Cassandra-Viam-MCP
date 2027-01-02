//! Sağlayıcı metinlerinin ortak temizliği ve sınırlı XML ayrıştırma.

use crate::{Result, SyncError};

/// DTD (dolayısıyla varlık genişletme ve dış varlık) kapalı; düğüm sayısı sınırlı.
pub(crate) fn xml<'a>(text: &'a str, what: &str) -> Result<roxmltree::Document<'a>> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 2_000_000,
        ..Default::default()
    };
    roxmltree::Document::parse_with_options(text, options)
        .map_err(|e| SyncError::Provider(format!("{what}: {e}")))
}

/// Ardışık boşlukları tek boşluğa indirir, denetim karakterlerini atar.
pub(crate) fn one_line(s: &str) -> String {
    clean(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Satır sonlarını `\n` yapar; sekme ve satır sonu dışındaki denetim karakterleriyle yazı yönünü değiştiren görünmez
/// karakterleri atar (metni olduğundan farklı gösterebilirler).
pub(crate) fn clean(s: &str) -> String {
    s.replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|c| {
            matches!(c, '\n' | '\t')
                || !(c.is_control()
                    || matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        })
        .collect()
}

/// Bayt sınırına göre, karakter ortasından bölmeden keser.
pub(crate) fn cut(mut s: String, max: usize) -> String {
    const MARK: &str = "\n\n[truncated by the collector]";
    if s.len() > max {
        let mut at = max.saturating_sub(MARK.len());
        while !s.is_char_boundary(at) {
            at -= 1;
        }
        s.truncate(at);
        s.push_str(MARK);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_xml_is_rejected() {
        let bomb = r#"<?xml version="1.0"?><!DOCTYPE a [<!ENTITY x "xxxxxxxxxx"><!ENTITY y "&x;&x;&x;">]><a>&y;</a>"#;
        assert!(xml(bomb, "t").is_err(), "entity expansion");
        let external = r#"<!DOCTYPE a [<!ENTITY x SYSTEM "file:///etc/passwd">]><a>&x;</a>"#;
        assert!(xml(external, "t").is_err(), "external entity");
        assert!(xml("<a><b></a>", "t").is_err(), "not well formed");
        assert!(xml("", "t").is_err());
    }

    #[test]
    fn deep_nesting_does_not_exhaust_the_stack() {
        let n = 200_000;
        let deep = format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
        let _ = xml(&deep, "t");
    }

    #[test]
    fn text_is_cleaned_without_losing_letters() {
        assert_eq!(one_line("  a\r\n\u{0}b\u{202e}\tğ  "), "a b ğ");
        assert_eq!(clean("x\r\ny\rz"), "x\ny\nz");
        let c = cut("ş".repeat(100), 60);
        assert!(c.len() <= 60 && c.ends_with("collector]"), "{c}");
        assert_eq!(cut("short".into(), 60), "short");
    }
}
