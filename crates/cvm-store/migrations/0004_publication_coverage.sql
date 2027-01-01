-- M3 / 0004: yayın başına kaynak kapsamı ve koşu yapılandırması.
--  * publication_source    : yayın oluşturulduğu ANDA her kaynağın durumu. `as_of` okumaları o günkü kapsamı
--                            bugünkü sağlık bilgisinden değil buradan bildirir. Ekle-yalnızca.
--  * sync_run.config_digest: koşunun eşleme/politika yapılandırması. Commit aynı kalsa da yapılandırma değiştiyse
--                            tarama yeniden yapılır (aksi halde değişiklik bir sonraki commit'e kadar uygulanmazdı).
--
-- Bu migration'dan ÖNCEKİ yayınlar için satır üretilmez: o anki kapsam kaydedilmemişti ve geriye dönük
-- uydurulmaz. Okuyucu bunu "kapsam kaydedilmemiş" olarak bildirir.

ALTER TABLE sync_run ADD COLUMN config_digest TEXT;

CREATE TABLE publication_source (
    publication_id   INTEGER NOT NULL REFERENCES publication (publication_id),
    source_id        TEXT NOT NULL REFERENCES source (source_id),
    -- Yayındaki içeriğin okunduğu sağlayıcı durumu (Git için tam commit). Bilinmiyorsa NULL.
    cursor           TEXT,
    -- Yayın anına kadarki son TAM yenileme; hiç olmadıysa NULL.
    refreshed_at     TEXT,
    -- Son yayımlanan tarama tam mıydı? 0 = sınır aşıldı, eksik; NULL = bilinmiyor.
    complete         INTEGER CHECK (complete IN (0, 1)),
    -- Yayın anındaki bayatlık eşiği (sonradan değişse de geçmiş cevap değişmez).
    stale_after_secs INTEGER NOT NULL CHECK (stale_after_secs > 0),
    PRIMARY KEY (publication_id, source_id)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER publication_source_no_update BEFORE UPDATE ON publication_source
BEGIN SELECT RAISE(ABORT, 'publication_source is immutable'); END;
CREATE TRIGGER publication_source_no_delete BEFORE DELETE ON publication_source
BEGIN SELECT RAISE(ABORT, 'publication_source is immutable'); END;
