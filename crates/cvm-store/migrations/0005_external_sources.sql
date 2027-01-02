-- M4 / 0005: dış kaynaklar (arXiv, GitHub Releases).
--  * work_topic         : bir work'ün hangi izleme konusunun seçicisine uyduğu. Ekle-yalnızca; `as_of` okuması yalnızca
--                         yayın anına kadarki atamaları görür (revision_location ile aynı kural).
--  * work_status_event  : sağlayıcıda geri çekilme / geri gelme. Kanıt silinmez, yeni bir DURUM kaydedilir.
--  * source_topic       : konu başına tarama kapsamı (neye kadar eksiksiz bakıldı?). Kaynağın bugünkü durumudur.
--  * collector_state    : toplayıcının kalıcı durumu (koşullu istek doğrulayıcıları, kaldığı yer). Değeri opaktır.
--  * provider_gate      : sağlayıcı başına TEK bağlantı, istekler arası bekleme ve "şu ana kadar sorma" bilgisi.
--                         Aynı depoyu kullanan bütün süreçler paylaşır.
--  * provider_datestamp : sağlayıcının "kayıt değişti" tarihi (OAI-PMH). Yayın tarihi DEĞİLDİR; bu yüzden
--                         source_revision'daki tarihlerden ayrı tutulur.

CREATE TABLE work_topic (
    work_id     TEXT NOT NULL REFERENCES work (work_id),
    topic       TEXT NOT NULL CHECK (length(topic) BETWEEN 1 AND 64),
    assigned_at TEXT NOT NULL,
    sync_run_id INTEGER REFERENCES sync_run (sync_run_id),
    PRIMARY KEY (work_id, topic)
) STRICT, WITHOUT ROWID;
CREATE INDEX work_topic_by_topic ON work_topic (topic, work_id);
CREATE TRIGGER work_topic_no_update BEFORE UPDATE ON work_topic
BEGIN SELECT RAISE(ABORT, 'work_topic is append-only'); END;
CREATE TRIGGER work_topic_no_delete BEFORE DELETE ON work_topic
BEGIN SELECT RAISE(ABORT, 'work_topic is append-only'); END;

CREATE TABLE work_status_event (
    event_id         INTEGER PRIMARY KEY,
    work_id          TEXT NOT NULL REFERENCES work (work_id),
    state            TEXT NOT NULL CHECK (state IN ('withdrawn', 'restored')),
    provider_version TEXT,
    reason           TEXT,
    observed_at      TEXT NOT NULL,
    sync_run_id      INTEGER REFERENCES sync_run (sync_run_id)
) STRICT;
CREATE INDEX work_status_event_lookup ON work_status_event (work_id, event_id);
CREATE TRIGGER work_status_event_no_update BEFORE UPDATE ON work_status_event
BEGIN SELECT RAISE(ABORT, 'work_status_event is append-only'); END;
CREATE TRIGGER work_status_event_no_delete BEFORE DELETE ON work_status_event
BEGIN SELECT RAISE(ABORT, 'work_status_event is append-only'); END;

CREATE TABLE source_topic (
    source_id  TEXT NOT NULL REFERENCES source (source_id),
    topic      TEXT NOT NULL CHECK (length(topic) BETWEEN 1 AND 64),
    title      TEXT NOT NULL,
    -- Bu ana kadar eksiksiz bakıldı; hiç eksiksiz tarama olmadıysa NULL.
    covered_to TEXT,
    -- Son tarama konunun penceresini bitirdi mi?
    complete   INTEGER NOT NULL CHECK (complete IN (0, 1)),
    checked_at TEXT NOT NULL,
    PRIMARY KEY (source_id, topic)
) STRICT, WITHOUT ROWID;

CREATE TABLE collector_state (
    source_id  TEXT NOT NULL REFERENCES source (source_id),
    key        TEXT NOT NULL,
    value_json TEXT NOT NULL CHECK (json_valid(value_json)),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (source_id, key)
) STRICT, WITHOUT ROWID;

CREATE TABLE provider_gate (
    provider        TEXT PRIMARY KEY,
    -- Bir sonraki isteğin en erken zamanı (süren istek varken: en geç biteceği an).
    next_request_at TEXT NOT NULL,
    -- Sağlayıcı "bekle" dediyse bu ana kadar hiç istek gönderilmez.
    blocked_until   TEXT,
    reason          TEXT
) STRICT;

CREATE TABLE provider_datestamp (
    work_id          TEXT PRIMARY KEY REFERENCES work (work_id),
    datestamp        TEXT NOT NULL,
    provider_version TEXT,
    observed_at      TEXT NOT NULL
) STRICT;
