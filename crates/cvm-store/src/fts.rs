//! FTS5 sorgu kurma. Kullanıcı metni ASLA doğrudan `MATCH`'e verilmez: FTS5 söz dizimi
//! (`"`, `*`, `NEAR`, `:`, `-`, `AND/OR/NOT`) kullanıcı denetimine bırakılırsa hata üretir
//! ya da kapsam dışı sütunlara erişim denenebilir.

const MAX_TERMS: usize = 16;

/// Türkçe `ı` / `İ` → `i` (migration 0002'deki görünümle aynı katlama), ardından küçük harf.
/// Rust'ın `to_lowercase`'i yerel ayardan bağımsızdır: `I` → `i`, `İ` → `i` + birleşik nokta;
/// bu yüzden `İ` önce açıkça katlanır.
pub fn fold(s: &str) -> String {
    s.replace('İ', "i").replace('ı', "i").to_lowercase()
}

/// M0 aramasıyla aynı tokenlaştırma: alfasayısal olmayanlarda böl, küçük harfe çevir,
/// >= 2 karakter, tekilleştir. Her terim tırnaklanır ve `OR` ile birleştirilir
/// (doğal dil sorularında tüm terimlerin eşleşmesi beklenemez; sıralamayı bm25 yapar).
pub fn match_expression(query: &str) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for raw in query.split(|c: char| !c.is_alphanumeric()) {
        if raw.chars().count() < 2 {
            continue;
        }
        let t = fold(raw);
        if !seen.contains(&t) {
            seen.push(t);
        }
        if seen.len() == MAX_TERMS {
            break;
        }
    }
    if seen.is_empty() {
        None
    } else {
        Some(
            seen.iter()
                .map(|t| format!("\"{t}\""))
                .collect::<Vec<_>>()
                .join(" OR "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_characters_are_neutralised() {
        assert_eq!(
            match_expression("ADR 0019?"),
            Some("\"adr\" OR \"0019\"".into())
        );
        assert_eq!(
            match_expression("a NEAR/2 \"b\" -c* title:x").unwrap(),
            "\"near\" OR \"title\""
        );
        assert_eq!(match_expression("  ?! x "), None);
    }

    #[test]
    fn turkish_dotted_and_dotless_i_fold_together() {
        assert_eq!(fold("ISPARTA ısı İstanbul"), "isparta isi istanbul");
        assert_eq!(
            match_expression("ÇALIŞMA ısı").unwrap(),
            "\"çalişma\" OR \"isi\""
        );
    }

    #[test]
    fn terms_are_deduplicated_and_capped() {
        assert_eq!(match_expression("go GO go").unwrap(), "\"go\"");
        let many = (0..40)
            .map(|i| format!("term{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            match_expression(&many).unwrap().matches("OR").count(),
            MAX_TERMS - 1
        );
    }
}
