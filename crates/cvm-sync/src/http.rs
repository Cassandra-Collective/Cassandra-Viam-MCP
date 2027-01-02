//! Dış sağlayıcılara çıkan TEK kapı.
//!
//! * Yalnızca `https`, yalnızca sağlayıcının koda yazılı adresleri; kullanıcı bilgisi ve farklı port yok.
//! * Yönlendirmeler elle izlenir: her adım aynı izin listesinden geçer.
//! * Ad çözümlendikten sonra adres denetlenir: özel, yerel, bağlantı-yerel... adrese bağlanılmaz. Bağlantı, denetlenen
//!   adrese kurulur (arada ikinci bir ad çözümlemesi yoktur).
//! * Gövde, süre, yönlendirme ve deneme sayısı sınırlıdır. Sıkıştırılmış yanıt istenmez ve kabul edilmez: sıkıştırma
//!   bombası diye bir sınıf yoktur.
//! * Sağlayıcı başına tek bağlantı ve en az bekleme, depodaki `provider_gate` ile süreçler arasında paylaşılır.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use cvm_store::Writer;

use crate::pipeline::{Run, RunError, RunResult};
use crate::time::{add_secs, format_epoch, parse_epoch, parse_http_date, Clock};
use crate::{Result, SyncError};

/// Kişi ya da proje bilgisi taşımayan genel istemci adı.
const USER_AGENT: &str = concat!("cvm-sync/", env!("CARGO_PKG_VERSION"));
const MAX_REDIRECTS: usize = 3;
/// İlk denemeden sonraki beklemeler (saniye).
const RETRY_WAITS: [u64; 2] = [5, 20];
/// Kapı bu kadar süre açılmazsa vazgeçilir.
const MAX_GATE_WAIT_SECS: i64 = 300;
/// Sağlayıcının isteyebileceği en uzun bekleme (bozuk bir başlık kaynağı süresiz susturamaz).
const MAX_BLOCK_SECS: i64 = 24 * 3600;
/// Süre verilmeden "çok fazla istek" denirse.
const DEFAULT_BLOCK_SECS: i64 = 60;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_bytes: u64,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Default)]
pub struct RawResponse {
    pub status: u16,
    /// Adlar küçük harf.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RawResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// Kural ihlali: yeniden denemek sonucu değiştirmez.
    Refused(String),
    /// Ağ hatası ya da zaman aşımı: yeniden denenebilir.
    Network(String),
}

/// TEK bir GET (yönlendirme izlemez). Testler bellekteki bir sağlayıcıyla değiştirir.
pub trait Transport: Send + Sync {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, String)],
        limits: &Limits,
    ) -> std::result::Result<RawResponse, HttpError>;
}

/// Genel internette yönlendirilebilir bir adres mi? Kuşkulu olan her aralık reddedilir.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => {
            // IPv4 taşıyan biçimler (eşlenmiş, uyumlu, NAT64, 6to4) içlerindeki adrese göre değerlendirilir.
            let s = a.segments();
            let low = Ipv4Addr::from((u32::from(s[6]) << 16) | u32::from(s[7]));
            if a.to_ipv4_mapped().is_some() || (s[0] == 0x64 && s[1] == 0xff9b && s[2] == 0) {
                return public_v4(low);
            }
            if s[0] == 0x2002 {
                return public_v4(Ipv4Addr::from((u32::from(s[1]) << 16) | u32::from(s[2])));
            }
            // Yalnızca küresel tek noktaya yayın bloğu (2000::/3); belge ve Teredo/ORCHID aralıkları hariç.
            a != Ipv6Addr::LOCALHOST
                && (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
                && s[0] != 0x3fff
        }
    }
}

fn public_v4(a: Ipv4Addr) -> bool {
    let o = a.octets();
    !(o[0] == 0
        || a.is_private()
        || a.is_loopback()
        || a.is_link_local()
        || a.is_broadcast()
        || a.is_documentation()
        || a.is_multicast()
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // taşıyıcı NAT'ı
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || o[0] >= 240)
}

/// Adresi izin listesine göre denetler; `https://<izinli ad>/...` dışındaki her biçim reddedilir.
pub fn check_url(url: &str, hosts: &[&str]) -> std::result::Result<(), HttpError> {
    let refuse = |why: &str| Err(HttpError::Refused(format!("{why}: {}", shown(url))));
    if url.len() > 8000 || !url.bytes().all(|b| (0x21..0x7f).contains(&b) && b != b'\\') {
        return refuse("malformed url");
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return refuse("only https is allowed");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Tam eşitlik: port, kullanıcı bilgisi, sondaki nokta ve büyük harf hileleri de burada elenir.
    if !hosts.contains(&authority) {
        return refuse("host is not approved for this source");
    }
    Ok(())
}

/// Hata metinlerinde adresin sorgu kısmı gösterilmez (uzun ve imza içerebilir).
fn shown(url: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

// ---- gerçek taşıma ------------------------------------------------------------------------------------

pub struct NetTransport {
    agent: ureq::Agent,
}

#[derive(Debug)]
struct PublicOnly {
    inner: ureq::unversioned::resolver::DefaultResolver,
    allow_local: bool,
}

impl ureq::unversioned::resolver::Resolver for PublicOnly {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> std::result::Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let found = self.inner.resolve(uri, config, timeout)?;
        // Tek bir özel adres bile varsa ad güvenilmezdir; "iyi" olanı seçmeye çalışmayız.
        if !self.allow_local && found.iter().any(|a| !is_public(a.ip())) {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "host resolves to a private or local address",
            )));
        }
        Ok(found)
    }
}

impl NetTransport {
    pub fn new() -> Self {
        Self::build(false)
    }

    /// Yalnızca testler: yerel bir sunucuya düz HTTP ile bağlanır.
    #[doc(hidden)]
    pub fn local_for_tests() -> Self {
        Self::build(true)
    }

    // `ring` sağlayıcısı kuantum sonrası anahtar değişimi sunmadığı için "deprecated" işaretli. Burada yalnızca herkese
    // açık veri okunur; alternatifi (aws-lc) her derlemeye CMake/NASM bağımlılığı getirirdi.
    #[allow(deprecated)]
    fn build(local: bool) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let config = ureq::Agent::config_builder()
            .https_only(!local)
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .max_response_header_size(64 * 1024)
            // Vekil sunucu, adres denetimini atlatırdı (adı vekil çözer).
            .proxy(None)
            .user_agent(USER_AGENT)
            .accept_encoding("identity")
            .tls_config(tls)
            .build();
        Self {
            agent: ureq::Agent::with_parts(
                config,
                ureq::unversioned::transport::DefaultConnector::default(),
                PublicOnly {
                    inner: Default::default(),
                    allow_local: local,
                },
            ),
        }
    }
}

impl Default for NetTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for NetTransport {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, String)],
        limits: &Limits,
    ) -> std::result::Result<RawResponse, HttpError> {
        let mut req = self
            .agent
            .get(url)
            .config()
            .timeout_global(Some(Duration::from_secs(limits.timeout_secs)))
            .build();
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        let fail = |e: ureq::Error| match &e {
            ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
                HttpError::Refused(format!("{}: {io}", shown(url)))
            }
            _ => HttpError::Network(format!("{}: {e}", shown(url))),
        };
        let mut res = req.call().map_err(fail)?;
        let status = res.status().as_u16();
        let headers: Vec<(String, String)> = res
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect();
        let mut body = Vec::new();
        res.body_mut()
            .as_reader()
            .take(limits.max_bytes + 1)
            .read_to_end(&mut body)
            .map_err(|e| HttpError::Network(format!("{}: {e}", shown(url))))?;
        Ok(RawResponse {
            status,
            headers,
            body,
        })
    }
}

// ---- kurallı istemci ----------------------------------------------------------------------------------

/// Bir sağlayıcının değişmez kuralları (yapılandırmadan genişletilemez).
#[derive(Debug, Clone, Copy)]
pub struct Provider {
    pub name: &'static str,
    pub hosts: &'static [&'static str],
    /// Bir isteğin bitişi ile sonrakinin başlangıcı arasındaki en az süre.
    pub min_gap_secs: i64,
}

pub(crate) struct Fetcher<'a> {
    pub transport: &'a dyn Transport,
    pub provider: Provider,
    pub limits: Limits,
}

impl Fetcher<'_> {
    /// Kapıdan geçer, yönlendirmeleri denetleyerek izler, geçici hatada sınırlı sayıda yeniden dener.
    /// Dönen durum 200, 304 ya da 4xx'tir (404 anlamlı bir cevaptır); 5xx ve hız sınırı hataya çevrilir.
    pub fn get(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        requests: &mut usize,
        url: &str,
        headers: &[(&str, String)],
    ) -> RunResult<RawResponse> {
        let mut url = url.to_owned();
        let mut redirects = 0;
        let mut attempt = 0;
        loop {
            check_url(&url, self.provider.hosts).map_err(|e| self.fail(e))?;
            let clock = run.runner.clock.as_ref();
            run.keep_lease(w)?;
            self.enter(w, clock)?;
            *requests += 1;
            let got = self.transport.get(&url, headers, &self.limits);
            // Boşluk isteğin BİTİŞİNDEN sayılır. Saat saniyeye yuvarlandığı için bir saniye eklenir.
            let t = clock.now();
            w.finish_request(
                self.provider.name,
                &add_secs(&t, self.provider.min_gap_secs + 1)?,
            )?;

            let problem = match got {
                Err(HttpError::Network(m)) => m,
                Err(e) => return Err(self.fail(e)),
                Ok(r) => {
                    if let Some(until) = self.told_to_wait(&r, &t)? {
                        w.block_provider(
                            self.provider.name,
                            &until,
                            &format!("http {}", r.status),
                        )?;
                        if !matches!(r.status, 200 | 304) {
                            return Err(RunError::Fail(format!(
                                "{} rate limit (http {}); no request before {until}",
                                self.provider.name, r.status
                            )));
                        }
                    }
                    match r.status {
                        301 | 302 | 303 | 307 | 308 => {
                            redirects += 1;
                            if redirects > MAX_REDIRECTS {
                                return Err(RunError::Fail(format!(
                                    "too many redirects from {}",
                                    shown(&url)
                                )));
                            }
                            url = resolve_location(&url, r.header("location").unwrap_or_default())
                                .map_err(|e| self.fail(e))?;
                            continue;
                        }
                        500..=599 => format!("{}: http {}", shown(&url), r.status),
                        200 | 304 | 400..=499 => {
                            if r.header("content-encoding")
                                .is_some_and(|e| !e.eq_ignore_ascii_case("identity"))
                            {
                                return Err(RunError::Fail(format!(
                                    "{}: compressed response was not requested",
                                    shown(&url)
                                )));
                            }
                            if r.body.len() as u64 > self.limits.max_bytes {
                                return Err(RunError::Fail(format!(
                                    "{}: response is larger than {} bytes",
                                    shown(&url),
                                    self.limits.max_bytes
                                )));
                            }
                            return Ok(r);
                        }
                        other => {
                            return Err(RunError::Fail(format!(
                                "{}: unexpected http {other}",
                                shown(&url)
                            )))
                        }
                    }
                }
            };
            let Some(wait) = RETRY_WAITS.get(attempt) else {
                return Err(RunError::Fail(problem));
            };
            attempt += 1;
            clock.sleep(*wait);
        }
    }

    fn fail(&self, e: HttpError) -> RunError {
        match e {
            HttpError::Refused(m) => RunError::Fail(format!("refused: {m}")),
            HttpError::Network(m) => RunError::Fail(m),
        }
    }

    /// Kapı açılana kadar bekler. Sağlayıcı "bekle" dediyse beklemez, koşuyu bitirir.
    fn enter(&self, w: &mut Writer, clock: &dyn Clock) -> RunResult<()> {
        let started = parse_epoch(&clock.now())?;
        loop {
            let now = clock.now();
            if let Some((until, why)) = w.provider_block(self.provider.name, &now)? {
                return Err(RunError::Fail(format!(
                    "{} asked us to wait ({why}); no request before {until}",
                    self.provider.name
                )));
            }
            let hold = add_secs(&now, self.limits.timeout_secs as i64 + 30)?;
            let Some(next) = w.begin_request(self.provider.name, &now, &hold)? else {
                return Ok(());
            };
            let now = parse_epoch(&now)?;
            if now - started > MAX_GATE_WAIT_SECS {
                return Err(RunError::Fail(format!(
                    "{} is busy with another worker's request",
                    self.provider.name
                )));
            }
            clock.sleep((parse_epoch(&next)? - now).clamp(1, 30) as u64);
        }
    }

    /// Yanıt bundan sonra beklemeyi gerektiriyorsa bitiş anı. Kota son istekle tükendiyse başarılı yanıtta da döner.
    fn told_to_wait(&self, r: &RawResponse, now: &str) -> RunResult<Option<String>> {
        let now_epoch = parse_epoch(now)?;
        let after = r
            .header("retry-after")
            .and_then(|v| match v.trim().parse::<i64>() {
                Ok(secs) => now_epoch.checked_add(secs),
                Err(_) => parse_epoch(&parse_http_date(v)?).ok(),
            });
        let reset = (r.header("x-ratelimit-remaining") == Some("0"))
            .then(|| r.header("x-ratelimit-reset")?.trim().parse::<i64>().ok())
            .flatten();
        let until = match r.status {
            429 => after.or(reset).unwrap_or(now_epoch + DEFAULT_BLOCK_SECS),
            // 403, hız sınırı da olabilir yetki hatası da: yalnızca başlık söylüyorsa beklenir.
            403 | 503 => match after.or(reset) {
                Some(t) => t,
                None => return Ok(None),
            },
            200 | 304 => match reset {
                Some(t) => t,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        let until = until.clamp(now_epoch + 1, now_epoch + MAX_BLOCK_SECS);
        // 503 + `Retry-After: 0` "hemen yeniden dene" demektir; olağan yeniden deneme yolu yeterlidir.
        if r.status == 503 && until - now_epoch <= 1 {
            return Ok(None);
        }
        Ok(Some(format_epoch(until)))
    }
}

/// `Location`: mutlak adres ya da aynı kökte bir yol.
fn resolve_location(from: &str, location: &str) -> std::result::Result<String, HttpError> {
    if location.starts_with("https://") {
        return Ok(location.to_owned());
    }
    if location.starts_with('/') && !location.starts_with("//") {
        let origin_len = "https://".len() + from["https://".len()..].find('/').unwrap_or(0);
        if origin_len > "https://".len() {
            return Ok(format!("{}{location}", &from[..origin_len]));
        }
    }
    Err(HttpError::Refused(format!(
        "unsupported redirect from {} to {}",
        shown(from),
        shown(location)
    )))
}

/// Sorgu değeri kodlaması (RFC 3986 ayrılmamış karakterler dışında her bayt).
pub(crate) fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn utf8(body: Vec<u8>, what: &str) -> Result<String> {
    String::from_utf8(body).map_err(|_| SyncError::Provider(format!("{what}: body is not UTF-8")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTS: &[&str] = &["export.arxiv.org"];

    #[test]
    fn only_https_to_an_exact_approved_host_passes() {
        assert!(check_url("https://export.arxiv.org/api/query?x=1", HOSTS).is_ok());
        for bad in [
            "http://export.arxiv.org/api",
            "https://export.arxiv.org:8443/api",
            "https://export.arxiv.org@evil.example/api",
            "https://user:pw@export.arxiv.org/api",
            "https://export.arxiv.org.evil.example/",
            "https://evil.example/?https://export.arxiv.org/",
            "https://evil.example#export.arxiv.org",
            "https://EXPORT.ARXIV.ORG/",
            "https://export.arxiv.org./",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://export.arxiv.org\\@evil.example/",
            "https://export.arxiv.org/a b",
            "https://export.arxiv.org/\r\nHost: x",
            "file:///etc/passwd",
            "",
        ] {
            assert!(
                matches!(check_url(bad, HOSTS), Err(HttpError::Refused(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn private_local_and_reserved_addresses_are_not_public() {
        for bad in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.8",
            "192.168.1.1",
            "198.18.0.1",
            "203.0.113.5",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001::1",
            "2001:db8::1",
            "fc00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad}");
        }
        for good in [
            "151.101.3.42",
            "140.82.121.6",
            "100.128.0.1",
            "172.32.0.1",
            "2a04:4e42::1",
            "::ffff:140.82.121.6",
        ] {
            assert!(is_public(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn redirects_resolve_only_to_absolute_https_or_the_same_origin() {
        let from = "https://api.github.com/repos/a/b?x=1";
        assert_eq!(
            resolve_location(from, "/repositories/1").unwrap(),
            "https://api.github.com/repositories/1"
        );
        assert_eq!(
            resolve_location(from, "https://x.example/").unwrap(),
            "https://x.example/"
        );
        for bad in ["", "//evil.example/", "http://api.github.com/", "next"] {
            assert!(resolve_location(from, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn query_values_cannot_break_out_of_the_parameter() {
        assert_eq!(encode("a \"b\"&c=ş"), "a%20%22b%22%26c%3D%C5%9F");
    }
}
