# M1 — Depolama ve sürüm modeli

Bu belge `crates/cvm-store` için tasarım kararlarını, değişmezleri ve **bilinen sınırları** kaydeder.

## Veri modeli

```
source ─┬─< work ─< source_revision ─< review_event      (revision'lar DEĞİŞMEZ; review ekle-yalnızca)
        ├─< sync_run                                      (staging_cursor ≠ yayın watermark'ı)
        └── source_health                                 (son deneme ≠ son TAM başarı)

publication ─< publication_member >─ source_revision      (her yayın work başına TAM BİR revision listeler)
current_publication (tek satır)                           (okuyucuların gördüğü yayın)
revision_fts  ← published_revision (görünüm)              (yalnızca yayımlanmış revision'lar)
```

**"Güncel" bir revision özelliği değil, yayın üyeliğidir.** Yeni sürüm gelince eski revision silinmez ya da
işaretlenmez; yeni yayın o work için başka revision'ı listeler. Bu yüzden `as_of` okumaları, geri alma ve
"neyi değiştirdi" soruları ek mekanizma gerektirmez.

### Değişmezlik (SQL tetikleyicileriyle, uygulama koduna güvenmeden)

| Tablo | Kural |
|---|---|
| `source_revision` | UPDATE ve DELETE reddedilir |
| `publication`, `publication_member` | UPDATE ve DELETE reddedilir; üye, kendi work'ünün revision'ı olmalı |
| `review_event` | Ekle-yalnızca |
| `work` | `work_id`, `source_id`, `kind` değişmez |
| `source` | Görünürlük (`shared` / `project`) bir kez atanır; sonradan değiştirmek geçmişin kapsamını sessizce değiştirirdi |

Revision kimliği **içerikten türetilir** (`RevisionId::from_content`, M0 kuralı). `add_revision` uyuşmayan
kimliği reddeder; aynı kimlik + aynı içerik = güvenli replay (`AlreadyPresent`); aynı kimlik + farklı içerik =
`RevisionConflict`. `Writer::verify()` her revision'ın kimliğini içerikten yeniden hesaplar.

## Yayın (`Writer::publish`) — tek `BEGIN IMMEDIATE` işlemi

1. `created_at` ve `watermark` geriye gidemez; revision, work'üne ait olmalı ve yayın zamanından önce kabul edilmiş olmalı.
2. Önceki üyelik kopyalanır, `set` uygulanır, `retire` çıkarılır.
3. Üyelik ve watermark değişmiyorsa **yeni yayın üretilmez** (replay güvenli); watermark ilerliyorsa üretilir
   ("kontrol ettik, değişmedi" bilgisi).
4. İlk kez yayımlanan revision'lar FTS5'e girer.
5. `current_publication` ilerler. Herhangi bir adım başarısızsa **hiçbir şey değişmez**.

`point_current_at(id)` mevcut bir yayına geri alma sağlar (yeni yayın üretmez).

## FTS5

* İçerik tablosu bir **görünümdür** (`published_revision`): `rebuild` ile artımlı dizin aynı kaynaktan beslenir
  ve sonuçlar bit-bit aynıdır (`tests/fts.rs`).
* Yayımlanmamış (staged) içerik dizine girmez; sıralama istatistiklerini etkilemez.
* **Türkçe katlama:** `unicode61` `ç ş ğ ö ü` işaretlerini kaldırır ama noktasız `ı` / noktalı `İ`'yi `i` ile
  eşitlemez. Görünüm ve sorgu (`fts::fold`) aynı katlamayı yapar; `calisma` ↔ `çalışma` eşleşir.
* Kullanıcı metni `MATCH`'e doğrudan verilmez: tokenlara bölünür, tırnaklanır, `OR` ile birleştirilir
  (en çok 16 terim). FTS5 söz dizimi (`"`, `*`, `NEAR`, `:`, `-`) çalıştırılamaz.

## Kapsam (scope)

Kapsam koşulu SQL içinde, sıralama ve `LIMIT`'ten **önce** uygulanır. Görünmeyen revision `None` döner
(var olmayanla aynı cevap); kaynak kapsaması listesinde de yer almaz. Testler: `tests/search_and_scope.rs`.

## M0'a yapılan düzeltmeler

M0 zip'i derlenmiyordu; M1'e başlamadan önce şunlar düzeltildi:

1. `cvm-core/src/policy.rs`: `PathRule` için eksik `PartialEq, Eq` (10 test derleme hatası).
2. `cvm-mcp`: `rmcp 3.8.0` + resolver'ın seçtiği `rmcp-macros 3.16.0` uyumsuzdu (`reject_cursor` bulunamıyor).
   `rmcp` ve `rmcp-macros` ikisi birden `=3.11.0` olarak sabitlendi; `main.rs` 3.11 API'sine uyarlandı
   (`ToolRouter` alanı, `#[tool_handler(router = ...)]`, `ServerConfig::new(...)`).
3. `cargo fmt --all`: M0 dosyaları rustfmt'den geçmemişti, CI'ın `fmt --check` adımı kırılırdı. Yalnızca mekanik biçim değişikliği.

## Bilinen sınırlar (dürüst liste)

1. **bm25 küçük korpusta dejenere olur.** 6 belgelik fixture'da "adr" ve "0019" belgelerin yarısında geçtiği için
   IDF ≈ 0'dır; `"What was the outcome recorded in ADR 0019?"` sorgusunda ADR belgesi 2. gelir. M0 kapısı
   (beklenen belge ilk 5'te) geçer. Sıralama kalitesi **M6**'dır. `bm25` değeri sorgular ve yayınlar arasında kıyaslanamaz.
2. **Sıralama istatistiği kapsamlar arası paylaşılır ve bu ÖLÇÜLDÜ:** proje-özel belgeler eklenince paylaşımlı
   çağıranın gördüğü *sıra* değişir (`tests/scope_isolation.rs`, `#[ignore]`). Sonuç listeleri ve sayılar sızmaz; sıra sızar.
   M7'ye kadar kimlik doğrulama olmadığından kapsam bir güvenlik sınırı değildir; paylaşımlı sunucu bu açık kapanmadan
   proje-özel kanıtla çalıştırılmaz. Karar ve M7 tasarımı: [`decisions/0001-fts-ranking-and-scope-isolation.md`](decisions/0001-fts-ranking-and-scope-isolation.md).
3. **"Tek yazıcı" süreç içinde tür düzeyinde, süreçler arasında SQLite kilidiyle sağlanır.** İki süreç yazmayı
   denerse biri `busy_timeout` (5 sn) boyunca bekler, sonra hata alır; veri bozulmaz. Dağıtımda tek sync süreci çalıştırın.
4. **Yedekleme:** WAL modunda `-wal`/`-shm` dosyaları vardır; dosya kopyalamak yerine SQLite backup API'si ya da
   `VACUUM INTO` kullanılmalıdır (M8).
5. **Bayatlık eşikleri** (`git 2 sa`, `release 12 sa`, `arXiv 36 sa`) `SourceKind::default_stale_after_secs` içinde
   sabit; M2'de katalogdan okunmalı.
6. **Sayfalama (cursor) yoktur;** `limit` 1–50 arasına sıkıştırılır. Cursor M3'te `cvm-query` katmanında eklendi.
7. **Doğrulama ortamı:** Rust 1.89 / Linux; araç zinciri de 1.89.0'a sabitli (test edilen = sabitlenen). `rustfmt` bu ortamda
   Rust 1.89'a ait değil, dağıtımın sürümüydü; CI'ın `cargo fmt --check` adımı farklı sonuç verirse `cargo fmt --all` çalıştırıp commit'leyin.
   `clippy` çalıştırılamadı. Gerçek Codex / Claude / Gemini istemcileriyle denenmedi.
