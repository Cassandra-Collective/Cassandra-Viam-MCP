# 0001 — FTS5 sıralaması ve kapsam yalıtımı

**Durum:** Kabul edildi (M1). **Kapanış:** sıralama kalitesi → M6, kapsam yalıtımı → M7.

> **M3 notu:** MCP araçları artık FTS5'in `bm25()` değerini kullanmaz; FTS5 yalnızca aday bulur, sıra yayının çağırana görünür
> üyelerinden hesaplanır (`crates/cvm-query/src/rank.rs`). Bu yüzden 2. maddedeki sıra sızıntısı **araç yüzeyinde yoktur**
> (`private_documents_do_not_change_what_a_shared_caller_sees`). `Reader::search` ve `cvm-store search` eski davranışı korur;
> aşağıdaki M7 kabul testi bu nedenle hâlâ `#[ignore]`. Kural 1 geçerliliğini korur: kapsam henüz bir güvenlik sınırı değildir.

## Bağlam

M1'in sonunda iki açık nokta kaldı:

1. **bm25 küçük korpusta dejenere olur.** 6 belgelik fixture'da terimlerin çoğu belgelerin yarısından fazlasında
   geçtiği için IDF ≈ 0'dır. Örnek: `"What was the outcome recorded in ADR 0019?"` sorgusunda ADR belgesi 2. gelir.
2. **FTS5 istatistikleri kapsamlar arasında paylaşılır.** Tek dizin var; proje-özel belgeler IDF'yi değiştirir.
   Bu **ölçüldü**: `tests/scope_isolation.rs` içinde 3 özel belge eklenince paylaşımlı kapsamdaki çağıranın gördüğü
   sıralama tersine döner (`[s1, s2]` → `[s2, s1]`). Sonuç listeleri ve sayılar sızmaz; **sıra sızar.**

## Karar

**İkisini de şimdi çözmüyoruz; ikisi için de kapanış noktası ve çalıştırılabilir kabul ölçütü belirlendi.**

| Konu | Neden şimdi değil | Kapanış | Kabul ölçütü |
|---|---|---|---|
| Sıralama kalitesi | 6 sentetik belgeye bm25 ayarı yapmak aşırı uydurmadır; gerçek korpus M4'ten sonra vardır | **M6** | İlk 5'te ≥ %80 beklenen kaynak recall'ı (spec Faz 2) |
| Kapsam yalıtımı | M7'ye kadar kimlik doğrulama yoktur; kapsam bir ortam değişkenidir (`CVM_SCOPE_PROJECT`), güvenlik sınırı değildir. FTS dizini **atılabilir bir projeksiyondur**: düzeltme veri göçü gerektirmez (yeni migration + `rebuild`) | **M7** | `tests/scope_isolation.rs::shared_ranking_is_independent_of_private_documents` (`#[ignore]` kalkar ve geçer) |

### Şimdiden geçerli kurallar

1. **Paylaşımlı bir sunucu, M7 kapanmadan proje-özel kanıtla çalıştırılmaz.** Plan zaten bunu sağlar (M7, M8 pilotundan önce);
   bu cümle, sırayı değiştirmeye kalkana karşı yazılı güvencedir.
2. **M3 ham `bm25` değerini istemciye döndürmez.** Zarfta sıra konumundan türetilen bir sayı kullanılır. Bu sızıntıyı
   kapatmaz (sıra hâlâ sızar) ama skor değerlerinin kıyaslanmasını engeller.
3. `Hit::bm25` yalnızca dahili kullanım içindir; sorgular ve yayınlar arasında kıyaslanamaz.

### M7'de uygulanacak tasarım (taslak)

Her kapsamın **etkin dizini tam olarak o kapsamın görebildiği kümeden** oluşur:

* `shared` dizini: yalnızca paylaşımlı belgeler (paylaşımlı çağıranlar bunu sorgular).
* `project:<ad>` dizini: paylaşımlı belgeler **+** o projenin belgeleri.

Böylece bir çağıranın gördüğü bm25 istatistiği, yalnızca görebildiği belgelerden hesaplanır. Bedel: paylaşımlı belgeler her
proje dizininde tekrarlanır (proje sayısı kadar); yeni proje eklenince paylaşımlı belgeler geriye dönük dizinlenir.
Alternatifler ve neden elendikleri:

* *Kapsam başına ayrı dizin, sonuçları birleştirme:* iki dizinin bm25 değerleri kıyaslanamaz.
* *Kendi skorlamamız (ör. M0'daki terim örtüşmesi):* sızıntı kalmaz ama sıralama kalitesi M6 hedefinin altında kalır.

## Sonuçlar

* M1 çıkış kriteri etkilenmez.
* `cargo test` yeşil kalır; açık, `cargo test -- --ignored` ile görülebilir.
