-- M2 / 0003: senkronizasyon desteği.
--  * source_lease     : kaynak başına tek aktif senkronizasyon (süresi dolan kira devralınabilir)
--  * sync_request     : webhook / elle tetikleme ("bu kaynağı hemen kontrol et")
--  * sync_run.notes   : uyarılar ve reddedilen yollar (hata olmayan bilgi)
--  * revision_location: bir revision'ın İÇERİĞİNİN gözlendiği yerler (yol, commit, bölüm). Ekle-yalnızca.
--
-- Neden revision_location? Revision kimliği içerikten türetilir; dosya içerik değişmeden yeniden adlandırılırsa
-- kimlik aynı kalır ama atıfın YENİ yolu göstermesi gerekir (spec R1: eski yol güncel aramadan çıkmalı).
-- source_revision.locator_json "ilk gözlenen yer" olarak değişmez kalır; güncel yer bu tablodan okunur.

CREATE TABLE source_lease (
    source_id   TEXT PRIMARY KEY REFERENCES source (source_id),
    holder      TEXT NOT NULL,
    acquired_at TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    CHECK (acquired_at <= expires_at)
) STRICT;

CREATE TABLE sync_request (
    source_id    TEXT PRIMARY KEY REFERENCES source (source_id),
    requested_at TEXT NOT NULL,
    reason       TEXT NOT NULL
) STRICT;

ALTER TABLE sync_run ADD COLUMN notes TEXT;

CREATE TABLE revision_location (
    location_id  INTEGER PRIMARY KEY,
    revision_id  TEXT NOT NULL REFERENCES source_revision (revision_id),
    locator_json TEXT NOT NULL CHECK (json_valid(locator_json)),
    observed_at  TEXT NOT NULL,
    sync_run_id  INTEGER REFERENCES sync_run (sync_run_id)
) STRICT;
CREATE INDEX revision_location_lookup ON revision_location (revision_id, observed_at, location_id);

-- M1'den gelen mevcut revision'lar için ilk konumu geriye dönük üret.
INSERT INTO revision_location (revision_id, locator_json, observed_at, sync_run_id)
SELECT revision_id, locator_json, admitted_at, sync_run_id FROM source_revision;

CREATE TRIGGER revision_location_no_update BEFORE UPDATE ON revision_location
BEGIN SELECT RAISE(ABORT, 'revision_location is append-only'); END;
CREATE TRIGGER revision_location_no_delete BEFORE DELETE ON revision_location
BEGIN SELECT RAISE(ABORT, 'revision_location is append-only'); END;
