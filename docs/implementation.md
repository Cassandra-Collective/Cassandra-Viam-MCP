# Uygulama durumu — M0 + M1 + M2

Milestone Planı'nın **M0 (Uyumluluk ve sözleşmeler)**, **M1 (Depolama ve sürüm modeli)** ve **M2 (İç Git senkronizasyonu ve yayımlama)** kısımları.

* M0 çıkış kriteri: *sabitlenmiş tek bir Rust MCP süreci, bir fixture sorgusunu şemaya uygun atıfla yanıtlıyor.*
* M1 çıkış kriteri: *fixture verisiyle revision ekleme, yayımlama ve FTS yeniden inşası testleri geçiyor.*
* M2 çıkış kriteri: *idempotent fetch/yayın, replay, silme ve başarısız yayın testleri geçiyor; önceki snapshot okunabilir kalıyor.*

> **Durum:** `cargo test --workspace --locked` → **164 test geçiyor** (+2 bilinçli `#[ignore]`; 16'sı M0×M1×M2 ortak testi), derleme uyarısız
> (Rust 1.89.0, Linux; araç zinciri aynı sürüme sabitli). M2, gerçek Cassandra deposuyla da denendi:
> 144 work, 144/144 atıf doğrulandı.
> **Doğrulanmayanlar:** `clippy` çalıştırılamadı; gerçek Codex / Claude / Gemini istemcileriyle denenmedi;
> `cargo fmt --check` farklı bir rustfmt sürümüyle doğrulandı; **hook testi geliştirme ortamında "belirsiz" kaldı**
> (ortamın `git`'i hook'ları yok sayıyor) ve ilk GitHub Actions koşusunda gerçekten doğrulanacak.
> Ayrıntılar: [`m1-developer-guide.md`](m1-developer-guide.md), [`m2-developer-guide.md`](m2-developer-guide.md), [`joint-tests.md`](joint-tests.md).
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
crates/cvm-mcp    MCP stdio adaptörü (rmcp'ye bağlı tek yer) + uçtan uca test
crates/cvm-store  M1: SQLite depo (migration'lar, değişmez revision, yayın, FTS5) + bakım CLI'ı
  migrations/     0001 çekirdek tablolar · 0002 FTS5 projeksiyonu · 0003 kira, sync isteği, revision konumları
  writer.rs       Tek yazıcı: kaynak, sync run, revision, review, publish, rebuild_fts, verify
  reader.rs       Salt okunur okuyucu: kapsamlı arama, as_of, geçmiş, kaynak kapsaması
  import.rs       M0 fixture korpusunu gerçek ingestion yolundan depoya aktarır
crates/cvm-sync   M2: iç Git senkronizasyonu (sertleştirilmiş mirror, yol politikası, eşleme, kira, zamanlayıcı, webhook kapısı, CLI)
  ingest.rs       Tek koşu: kira → fetch → tara → eşle → hazırla → yayımla → kaydet
  mapping.rs      Dosya → work: numaralı dosyalar, tek dosya, başlık bölümleri; çakışmada betimleyici kimlik
  git.rs          `git` CLI sarmalayıcısı: bare mirror, çalışma ağacı yok, hook/submodule kapalı
crates/cvm-e2e    ORTAK testler: M0 sözleşmesi × M1 depo × M2 senkronizasyon (üretim kodu yok; bkz. docs/joint-tests.md)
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
| `server/discover` + eski initialize testleri | Eski akış: `tests/stdio_handshake.rs`. `server/discover` için fixture **eklenmeli** (tel formatı doğrulanmadı) |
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

* `cvm-mcp` hâlâ M0'ın bellek içi aramasını kullanır; MCP aracını depoya bağlamak **M3**'tür
  (cursor, `as_of`, `get_item`, `get_source_status` da orada).
* Sıralama kalitesi (bm25 ayarı, ≥%80 top-5 recall) **M6**'dır. Minik fixture korpusunda bm25 dejenere olur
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

## Bilinçli sınırlar (M2)

* Yalnızca Git kaynağı; arXiv ve GitHub Releases adaptörleri **M4**.
* Webhook için HTTP dinleyicisi, TLS ve kimlik doğrulama **M7**.
* Özel depo/token kimlik doğrulaması gerçek bir özel depoyla denenmedi.
* Ayrıntılı liste: [`m2-developer-guide.md`](m2-developer-guide.md), bölüm 7.
