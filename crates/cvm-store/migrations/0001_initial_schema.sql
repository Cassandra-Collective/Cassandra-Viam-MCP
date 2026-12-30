-- M1 / 0001: çekirdek tablolar.
-- Zaman damgaları RFC 3339 UTC metindir (YYYY-MM-DDTHH:MM:SSZ); sözlüksel sıra = zaman sırası.
-- Değişmezlik tetikleyicilerle zorlanır: source_revision, publication, publication_member
-- ve review_event ekle-yalnızca tablolardır.

CREATE TABLE source (
    source_id          TEXT PRIMARY KEY CHECK (source_id GLOB 'src:*'),
    display_name       TEXT NOT NULL,
    kind               TEXT NOT NULL CHECK (kind IN ('git', 'arxiv', 'github_release', 'other')),
    license            TEXT NOT NULL,
    attribution        TEXT NOT NULL,
    visibility_scope   TEXT NOT NULL CHECK (visibility_scope IN ('shared', 'project')),
    visibility_project TEXT,
    -- Bu süreden eski son başarılı yenileme = bayat (varsayılanlar: git 2 sa, release 12 sa, arXiv 36 sa).
    stale_after_secs   INTEGER NOT NULL CHECK (stale_after_secs > 0),
    created_at         TEXT NOT NULL,
    CHECK ((visibility_scope = 'project') = (visibility_project IS NOT NULL))
) STRICT;

-- Görünürlük bir kez atanır. Sonradan değiştirmek, geçmiş revision'ların kapsamını sessizce
-- değiştirirdi; bu bilinçli bir veri göçü gerektirir.
CREATE TRIGGER source_visibility_frozen
BEFORE UPDATE OF visibility_scope, visibility_project ON source
WHEN OLD.visibility_scope IS NOT NEW.visibility_scope
  OR OLD.visibility_project IS NOT NEW.visibility_project
BEGIN
    SELECT RAISE(ABORT, 'source visibility is frozen');
END;

CREATE TABLE sync_run (
    sync_run_id      INTEGER PRIMARY KEY,
    source_id        TEXT NOT NULL REFERENCES source (source_id),
    started_at       TEXT NOT NULL,
    finished_at      TEXT,
    outcome          TEXT NOT NULL CHECK (outcome IN ('running', 'succeeded', 'partial', 'failed')),
    -- Staging cursor'ı: getirmenin nereye kadar ilerlediği. Yayın watermark'ından AYRIDIR.
    staging_cursor   TEXT,
    items_seen       INTEGER NOT NULL DEFAULT 0 CHECK (items_seen >= 0),
    items_admitted   INTEGER NOT NULL DEFAULT 0 CHECK (items_admitted >= 0),
    error            TEXT,
    CHECK ((outcome = 'running') = (finished_at IS NULL))
) STRICT;
CREATE INDEX sync_run_by_source ON sync_run (source_id, started_at);

-- Kaynak sağlığı: son deneme ile son TAM başarı ayrı tutulur (kısmi koşu başarı sayılmaz).
CREATE TABLE source_health (
    source_id            TEXT PRIMARY KEY REFERENCES source (source_id),
    last_attempt_at      TEXT,
    last_attempt_outcome TEXT CHECK (last_attempt_outcome IN ('succeeded', 'partial', 'failed')),
    last_success_at      TEXT
) STRICT;

CREATE TABLE work (
    work_id    TEXT PRIMARY KEY CHECK (work_id GLOB 'work:*'),
    source_id  TEXT NOT NULL REFERENCES source (source_id),
    kind       TEXT NOT NULL CHECK (kind IN ('hypothesis', 'stage', 'adr', 'preprint', 'release', 'note')),
    created_at TEXT NOT NULL
) STRICT;

CREATE TRIGGER work_identity_frozen
BEFORE UPDATE OF work_id, source_id, kind ON work
BEGIN
    SELECT RAISE(ABORT, 'work identity is frozen');
END;

CREATE TABLE source_revision (
    revision_pk       INTEGER PRIMARY KEY,
    revision_id       TEXT NOT NULL UNIQUE CHECK (revision_id GLOB 'rev:*'),
    work_id           TEXT NOT NULL REFERENCES work (work_id),
    sync_run_id       INTEGER REFERENCES sync_run (sync_run_id),
    -- Sağlayıcıya özgü sürüm işareti: Git commit'i, 'v2', release etiketi.
    version_label     TEXT,
    content_sha256    TEXT NOT NULL CHECK (length(content_sha256) = 64),
    title             TEXT NOT NULL,
    body              TEXT NOT NULL,
    locator_json      TEXT NOT NULL CHECK (json_valid(locator_json)),
    -- Ayrı tarih alanları (reviewed_at, review_event tablosundadır):
    published_at      TEXT,           -- yayıncının söylediği yayın tarihi
    source_updated_at TEXT,           -- kaynağın söylediği son güncelleme
    discovered_at     TEXT NOT NULL,  -- ilk gördüğümüz an
    admitted_at       TEXT NOT NULL,  -- doğrulanıp yayına uygun hale geldiği an
    CHECK (discovered_at <= admitted_at)
) STRICT;
CREATE INDEX source_revision_by_work ON source_revision (work_id, admitted_at);

CREATE TRIGGER source_revision_no_update BEFORE UPDATE ON source_revision
BEGIN SELECT RAISE(ABORT, 'source_revision is immutable'); END;
CREATE TRIGGER source_revision_no_delete BEFORE DELETE ON source_revision
BEGIN SELECT RAISE(ABORT, 'source_revision is immutable'); END;

CREATE TABLE review_event (
    review_event_id INTEGER PRIMARY KEY,
    revision_id     TEXT NOT NULL REFERENCES source_revision (revision_id),
    state           TEXT NOT NULL CHECK (state IN ('discovered', 'reviewed', 'needs_review')),
    occurred_at     TEXT NOT NULL,  -- state = 'reviewed' iken reviewed_at budur
    reviewer        TEXT
) STRICT;
CREATE INDEX review_event_by_revision ON review_event (revision_id, occurred_at);

CREATE TRIGGER review_event_no_update BEFORE UPDATE ON review_event
BEGIN SELECT RAISE(ABORT, 'review_event is append-only'); END;
CREATE TRIGGER review_event_no_delete BEFORE DELETE ON review_event
BEGIN SELECT RAISE(ABORT, 'review_event is append-only'); END;

CREATE TABLE publication (
    publication_id INTEGER PRIMARY KEY,
    created_at     TEXT NOT NULL,
    -- Yayımlanmış verinin ne kadar güncel olduğu (M0 zarfındaki published_watermark).
    watermark      TEXT NOT NULL,
    note           TEXT
) STRICT;

CREATE TRIGGER publication_no_update BEFORE UPDATE ON publication
BEGIN SELECT RAISE(ABORT, 'publication is immutable'); END;
CREATE TRIGGER publication_no_delete BEFORE DELETE ON publication
BEGIN SELECT RAISE(ABORT, 'publication is immutable'); END;

-- Her yayın, work başına TAM OLARAK bir güncel revision listeler (üyelik).
CREATE TABLE publication_member (
    publication_id INTEGER NOT NULL REFERENCES publication (publication_id),
    work_id        TEXT NOT NULL REFERENCES work (work_id),
    revision_id    TEXT NOT NULL REFERENCES source_revision (revision_id),
    PRIMARY KEY (publication_id, work_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX publication_member_by_revision ON publication_member (revision_id);

CREATE TRIGGER publication_member_work_matches BEFORE INSERT ON publication_member
BEGIN
    SELECT RAISE(ABORT, 'revision does not belong to work')
    WHERE NOT EXISTS (
        SELECT 1 FROM source_revision WHERE revision_id = NEW.revision_id AND work_id = NEW.work_id
    );
END;
CREATE TRIGGER publication_member_no_update BEFORE UPDATE ON publication_member
BEGIN SELECT RAISE(ABORT, 'publication_member is immutable'); END;
CREATE TRIGGER publication_member_no_delete BEFORE DELETE ON publication_member
BEGIN SELECT RAISE(ABORT, 'publication_member is immutable'); END;

-- Okuyucuların gördüğü yayın: tek satır, yalnızca publish işlemi içinde ilerletilir.
CREATE TABLE current_publication (
    singleton      INTEGER PRIMARY KEY CHECK (singleton = 1),
    publication_id INTEGER NOT NULL REFERENCES publication (publication_id)
) STRICT;
