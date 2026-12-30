-- M1 / 0002: FTS5 projeksiyonu.
-- Dizin YALNIZCA en az bir yayında yer almış revision'ları içerir; hazırlanmış (staged) ama
-- yayımlanmamış içerik sıralama istatistiklerini etkilemez. Dizin, içerik tablosundan her an
-- yeniden üretilebilir: INSERT INTO revision_fts(revision_fts) VALUES('rebuild').
-- Yayın üyeliğine göre filtreleme sorgu zamanında yapılır (reader.rs).

-- Türkçe katlama: unicode61 `ç ş ğ ö ü` işaretlerini kaldırır ama noktasız `ı` / noktalı `İ`
-- harflerini `i` ile eşitlemez; bu yüzden dizinlenen metinde ve sorguda (fts.rs) aynı katlama yapılır.
CREATE VIEW published_revision AS
SELECT r.revision_pk,
       replace(replace(r.title, 'ı', 'i'), 'İ', 'i') AS title,
       replace(replace(r.body,  'ı', 'i'), 'İ', 'i') AS body
FROM source_revision r
WHERE EXISTS (SELECT 1 FROM publication_member m WHERE m.revision_id = r.revision_id);

CREATE VIRTUAL TABLE revision_fts USING fts5(
    title,
    body,
    content = 'published_revision',
    content_rowid = 'revision_pk',
    tokenize = 'unicode61 remove_diacritics 2'
);
