# Uygulama durumu — M0 + M1 + M2 + M3

Milestone Planı'nın **M0 (Uyumluluk ve sözleşmeler)**, **M1 (Depolama ve sürüm modeli)**, **M2 (İç Git senkronizasyonu ve yayımlama)** ve **M3 (İlk MCP dikey dilimi)** kısımları.

* M0 çıkış kriteri: *sabitlenmiş tek bir Rust MCP süreci, bir fixture sorgusunu şemaya uygun atıfla yanıtlıyor.*
* M1 çıkış kriteri: *fixture verisiyle revision ekleme, yayımlama ve FTS yeniden inşası testleri geçiyor.*
* M2 çıkış kriteri: *idempotent fetch/yayın, replay, silme ve başarısız yayın testleri geçiyor; önceki snapshot okunabilir kalıyor.*
* M3 çıkış kriteri: *R1 ve R3 Cassandra fixture'larında geçiyor; pilot mühendis bir hipotezi ve sonucunu sabit bir commit'ten atıflarıyla alabiliyor.*

> **Durum:** `cargo test --workspace --locked` → **214 test geçiyor** (+3 bilinçli `#[ignore]`: iki ağ testi ve M7'ye kadar açık
> kapsam boşluğu). `cargo fmt --check` ve `cargo clippy` uyarısız (Rust 1.89.0, Windows 11). İki ağ testi gerçek Cassandra
> deposuyla elle çalıştırıldı: 144 work, 144/144 atıf ve 1028 bağlantının kanıt satırı aynı commit'te çözüldü.
> **Doğrulanmayanlar:** gerçek Codex / Claude / Gemini istemcileriyle denenmedi; M3 değişiklikleri Linux'ta çalıştırılmadı
> (Unix'e özgü hook ve symlink testleri Windows'ta derlenmez, CI'da koşar).
> Ayrıntılar: [`m1-developer-guide.md`](m1-developer-guide.md), [`m2-developer-guide.md`](m2-developer-guide.md), [`m3-developer-guide.md`](m3-developer-guide.md), [`m3-change-guide.md`](m3-change-guide.md), [`joint-tests.md`](joint-tests.md).
> **Açık karar kaydı:** [`decisions/0001-fts-ranking-and-scope-isolation.md`](decisions/0001-fts-ranking-and-scope-isolation.md).

## Yapı

```
crates/cvm-core   Alan çekirdeği (SDK'dan bağımsız)
  ids.rs          SourceId / WorkId / RevisionId (içerik özetinden değişmez revision ID)
  envelope.rs     v1 yanıt zarfı: Status, Locator, Citation, Coverage, tarih alanları ayrı
  fixtures.rs     Sentetik korpus + bütünlük kontrolü (digest, kaynak, görünürlük)
  policy.rs       Path allowlist + atıf/lisans eşlemesi (symlink, .git, traversal, boyut reddi)
  search.rs       Kapsamlı arama (scope eşleştirmeden ÖNCE uygulanır)
  validate.rs     Zarf sözleşmesi doğrulayıcı (atıfsız sonuç istemciye gitmez)
  catalog.rs      İzleme kataloğu ve R1–R8 eşlemesi için kapı testleri
crates/cvm-mcp    MCP stdio adaptörü (rmcp'ye bağlı tek yer): üç araç, şemalar, hata ayrımı + uçtan uca testler
crates/cvm-query  M3: araçların SDK'dan bağımsız mantığı (arama, kayıt okuma, kaynak durumu)
  service.rs      Girdi doğrulama, snapshot seçimi, kapsam, cevap
  cursor.rs       Yayına, sorguya ve kapsama bağlı opak cursor
  rank.rs         Yayının görünür üyelerinden hesaplanan sıralama
  links.rs        Metindeki atıflardan kayıtlar arası bağlantılar
crates/cvm-store  M1: SQLite depo (migration'lar, değişmez revision, yayın, FTS5) + bakım CLI'ı
  migrations/     0001 çekirdek tablolar · 0002 FTS5 projeksiyonu · 0003 kira, sync isteği, revision konumları · 0004 yayın başına kaynak kapsamı
  writer.rs       Tek yazıcı: kaynak, sync run, revision, review, publish, rebuild_fts, verify
  reader.rs       Salt okunur okuyucu: kapsamlı arama, as_of, geçmiş, kaynak kapsaması
  serving.rs      Yayına bağlı, kapsam süzgeçli okumalar (M3)
  import.rs       M0 fixture korpusunu gerçek ingestion yolundan depoya aktarır
crates/cvm-sync   M2: iç Git senkronizasyonu (sertleştirilmiş mirror, yol politikası, eşleme, kira, zamanlayıcı, webhook kapısı, CLI)
  ingest.rs       Tek koşu: kira → fetch → tara → eşle → hazırla → yayımla → kaydet
  mapping.rs      Dosya → work: numaralı dosyalar, tek dosya, başlık bölümleri; çakışmada betimleyici kimlik
  git.rs          `git` CLI sarmalayıcısı: bare mirror, çalışma ağacı yok, hook/submodule kapalı
crates/cvm-e2e    ORTAK testler: M0 sözleşmesi × M1 depo × M2 senkronizasyon × M3 sorgu (üretim kodu yok; bkz. docs/joint-tests.md)
config/           cassandra.example.toml (gerçek depo için hazır yapılandırma)
fixtures/m0       corpus.json, path_policy.json, watch_topics.json, requirements.json
scripts           rehash_corpus.py (fixture revision ID'lerini yeniden hesaplar)
```

## Çalıştırma

```bash
cargo fmt --all
cargo test --workspace          # ilk çalıştırma Cargo.lock üretir → commit'le
cargo build --release
npx @modelcontextprotocol/inspector --cli ./target/release/cvm-mcp --method tools/list
npx @modelcontextprotocol/inspector --cli ./target/release/cvm-mcp \
  --method tools/call --tool-name search_knowledge --tool-arg query="hypothesis 027"

# gerçek depodan (CVM_DB yoksa sentetik fixture sunulur ve her cevap bunu uyarı olarak söyler)
cargo run -p cvm-sync -- run-once config/cassandra.example.toml viam.db
CVM_DB=viam.db ./target/release/cvm-mcp

# özel proje kapsamıyla (M7'ye kadar ortam değişkeni; araç argümanı değildir)
CVM_SCOPE_PROJECT=proj-alpha ./target/release/cvm-mcp
```

### M1: depo CLI'ı

```bash
cargo run -p cvm-store -- migrate        viam.db
cargo run -p cvm-store -- import-fixture viam.db          # boş depoya M0 korpusu
cargo run -p cvm-store -- check          viam.db          # bütünlük; sorun varsa çıkış kodu 1
cargo run -p cvm-store -- rebuild-fts    viam.db          # FTS5'i içerikten yeniden üretir + doğrular
cargo run -p cvm-store -- search         viam.db "context compaction" [--project proj-alpha]
```

## M0 görev durumu

| Görev | Durum |
|---|---|
| Rust toolchain + rmcp sürümünü sabitle | `rust-toolchain.toml` (1.89.0 — test edilen sürüm), `rmcp = "=3.11.0"` **ve** `rmcp-macros = "=3.11.0"` (macros ayrıca sabitlenmezse cargo en yeni 3.x'i seçer ve derleme kırılır) |
| İstemcilerin MCP protokol sürümlerini kaydet | **Elle**: Codex / Claude / Gemini sürümlerini bir tabloya yaz |
| `server/discover` + eski initialize testleri | Eski akış: `tests/stdio_handshake.rs`; `server/discover` ve `initialize`'sız çağrı: `tests/tools.rs` |
| Onboarding commit envanteri, allowlist, atıf eşlemesi | Veri + kurallar: `path_policy.json`, `policy.rs`. Gerçek repo envanteri **elle** |
| Sentetik fixture'lar | `corpus.json`: dahili zincir (Hypothesis 027 → Stage 62 → ADR 0019), v1→v2 preprint, proje-özel not |
| v1 zarf, ID kuralları, lisans politikası | Zarf + ID: kodda. Lisans politikası: kaynak başına `license` / `attribution` alanı; **politika metni** spec'ten |
| İzleme konusu başına ≥2 soru, ≥1 dahili-harici | `watch_topics.json` **PLACEHOLDER** (tek konu); kapı testi hazır |
| R1–R8 → fixture/operasyonel kontrol | `requirements.json` + test (R4–R8 henüz `planned`) |

## M1 görev durumu

| Görev | Durum |
|---|---|
| SQLite migration altyapısı | `migrate.rs`: sürümlü, sağlama toplamlı (CRLF-bağımsız), geçmişi düzenlenmiş / gelecekten gelen veritabanını reddeder |
| Source, SyncRun, Work, SourceRevision, Publication | `0001_initial_schema.sql` + `source_health`, `review_event`, `current_publication`; revision/publication/üyelik/review **tetikleyicilerle değişmez** |
| Ayrı tarih alanları | `published_at`, `source_updated_at`, `discovered_at`, `admitted_at` revision'da; `reviewed_at` ekle-yalnızca `review_event`'te |
| FTS5 projeksiyonu + yeniden inşa | `0002_fts_projection.sql`; yalnızca yayımlanmış revision'lar dizinlenir; `rebuild` sonucu artımlı dizinle **bit-bit aynı** (testli) |
| Tek yazıcı, salt okunur serving bağlantıları | `Writer` (WAL, `BEGIN IMMEDIATE`) / `Reader` (`READ_ONLY` + `query_only`, migration çalıştırmaz) |

## Bilinçli sınırlar

* Sıralama kalitesi (bm25 ayarı, ≥%80 top-5 recall) **M6**'dır. M3, sırayı yayın başına sabit tutar ama kaliteyi ayarlamaz. Minik fixture korpusunda bm25 dejenere olur
  (bkz. `m1-storage.md`, "Bilinen sınırlar").
* Kaynak adaptörleri, Git senkronizasyonu ve publisher akışı **M2**'dedir; M1 yalnızca depo katmanıdır.

## M2 görev durumu

| Görev | Durum |
|---|---|
| Yönetilen mirror; commit'in değişmez ağacından ayrıştırma | `git.rs`: bare mirror, çalışma ağacı yok, `ls-tree` + `cat-file --batch` |
| Hook ve submodule kapalı; symlink, kapsam dışı yol, büyük dosya reddi | `scan.rs` + `git.rs`; ayrıca ikili/UTF-8 olmayan dosya reddi. **Hook sertleştirmesi ilk CI koşusunda doğrulanacak** |
| Locator çıkarımı (repo, ref, commit, yol, bölüm/satır) | `mapping.rs`; her atıf `commit:yol` + satır aralığını saklanan içerikle birebir üretiyor (testli) |
| Silinen ve yeniden adlandırılan yol takibi | Yeniden adlandırma aynı work'ü korur, yeni konum eklenir (`revision_location`); silme work'ü geri çeker, geçmiş okunur kalır |
| Kaynak başına kira, 30 dk yoklama, jitter, sınırlı backoff | `schedule.rs`, `source_lease`; süresi dolan kira devralınır, kiranın kaybı yayını engeller |
| Publisher: tek işlem, staging cursor ≠ yayın watermark | `ingest.rs` + M1 `publish`; cursor yalnızca `succeeded` koşuda ilerler |
| İmzalı webhook + kayıp webhook için yoklama | `webhook.rs` (karar mantığı; HTTP dinleyici M7); HMAC-SHA256 RFC 4231 vektörleriyle doğrulandı |

## M3 görev durumu

| Görev | Durum |
|---|---|
| `search_knowledge`, `get_item`, `get_source_status` | `cvm-query` + `cvm-mcp`; girdi ve çıktı şemaları ilan edilir |
| Girdi ve erişim doğrulaması | Kapsam yalnızca süreç yapılandırmasından gelir; kapsam dışı kayıt "yok" ile aynı cevabı alır |
| Yapılandırılmış çıktı + JSON metin; `isError` / protokol hatası ayrımı | `crates/cvm-mcp/tests/tools.rs` |
| Yayına, sorguya ve kapsama bağlı cursor | Yenileme araya girse de tekrar/atlama yok (testli) |
| `as_of` okumaları | Eski revision, eski konum, o günkü inceleme durumu ve o günkü kaynak kapsamı |
| Hipotez → stage → sonuç zinciri | Aynı snapshot'tan metin atıflarıyla; kanıt satırı atıflı; belirsiz numaralar işaretli |
| Entegrasyon testleri | `crates/cvm-e2e/tests/m3_service.rs` (replay, silme, kapsam, `as_of`, cursor); gerçek depo: `m3_live.rs` |

`topic` süzgeci yoktur: hiçbir kayıt henüz konu taşımaz (**M4**). Diğer sınırlar:
[`m3-developer-guide.md`](m3-developer-guide.md), bölüm 5.

## Bilinçli sınırlar (M2)

* Yalnızca Git kaynağı; arXiv ve GitHub Releases adaptörleri **M4**.
* Webhook için HTTP dinleyicisi, TLS ve kimlik doğrulama **M7**.
* Özel depo/token kimlik doğrulaması gerçek bir özel depoyla denenmedi.
* Ayrıntılı liste: [`m2-developer-guide.md`](m2-developer-guide.md), bölüm 7.
