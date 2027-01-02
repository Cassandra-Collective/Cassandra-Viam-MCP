//! Gerçek soketler üzerinden taşıma katmanı: yerel, betikli bir HTTP sunucusu.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cvm_sync::http::{HttpError, Limits, NetTransport, Transport};

const LIMITS: Limits = Limits {
    max_bytes: 1000,
    timeout_secs: 2,
};

/// Her bağlantıya `reply` uygulayan sunucu. Dönen sayaç, gelen bağlantı sayısıdır.
fn serve(reply: impl Fn(&str, TcpStream) + Send + 'static) -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let n = hits.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            n.fetch_add(1, Ordering::SeqCst);
            let mut s = s;
            let mut buf = Vec::new();
            let mut b = [0u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut b) {
                    Ok(k) if k > 0 => buf.extend_from_slice(&b[..k]),
                    _ => break,
                }
            }
            reply(&String::from_utf8_lossy(&buf), s);
        }
    });
    (port, hits)
}

#[test]
fn a_plain_answer_arrives_with_lowercase_headers_and_a_generic_client_name() {
    let (tx, rx) = std::sync::mpsc::channel();
    let (port, _) = serve(move |req, mut s| {
        tx.send(req.to_lowercase()).unwrap();
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nETag: \"x\"\r\nContent-Length: 2\r\n\r\nhi");
    });
    let r = NetTransport::local_for_tests()
        .get(
            &format!("http://127.0.0.1:{port}/a?b=1"),
            &[("accept", "text/plain".into())],
            &LIMITS,
        )
        .unwrap();
    assert_eq!((r.status, r.body.as_slice()), (200, b"hi".as_slice()));
    assert_eq!(r.header("etag"), Some("\"x\""));
    let req = rx.recv().unwrap();
    assert!(req.starts_with("get /a?b=1 http/1.1"), "{req}");
    assert!(
        req.contains("user-agent: cvm-sync/") && !req.contains('@'),
        "{req}"
    );
    assert!(req.contains("accept: text/plain"), "{req}");
    assert!(!req.contains("gzip"), "{req}");
}

#[test]
fn an_endless_body_is_cut_just_above_the_limit() {
    let (port, _) = serve(|_, mut s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
        while s.write_all(&[b'x'; 4096]).is_ok() {}
    });
    let r = NetTransport::local_for_tests()
        .get(&format!("http://127.0.0.1:{port}/"), &[], &LIMITS)
        .unwrap();
    assert_eq!(r.body.len(), 1001, "one byte over, so the caller can tell");
}

#[test]
fn a_silent_or_dripping_server_hits_the_total_timeout() {
    for drip in [false, true] {
        let (port, _) = serve(move |_, mut s| {
            if drip {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 900\r\n\r\n");
            }
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(250));
                if drip && s.write_all(b"x").is_err() {
                    return;
                }
            }
        });
        let t = Instant::now();
        let e = NetTransport::local_for_tests()
            .get(&format!("http://127.0.0.1:{port}/"), &[], &LIMITS)
            .unwrap_err();
        assert!(matches!(e, HttpError::Network(_)), "{e:?}");
        assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    }
}

#[test]
fn a_truncated_body_is_an_error() {
    let (port, _) = serve(|_, mut s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\nshort");
    });
    let e = NetTransport::local_for_tests()
        .get(&format!("http://127.0.0.1:{port}/"), &[], &LIMITS)
        .unwrap_err();
    assert!(matches!(e, HttpError::Network(_)), "{e:?}");
}

#[test]
fn redirects_are_returned_not_followed() {
    let (target, hits) = serve(|_, _| {});
    let (port, _) = serve(move |_, mut s| {
        let _ = s.write_all(
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target}/\r\nContent-Length: 0\r\n\r\n")
                .as_bytes(),
        );
    });
    let r = NetTransport::local_for_tests()
        .get(&format!("http://127.0.0.1:{port}/"), &[], &LIMITS)
        .unwrap();
    assert_eq!(r.status, 302);
    assert!(r.header("location").is_some());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn the_real_transport_never_reaches_a_local_or_plain_http_address() {
    let (port, hits) = serve(|_, _| {});
    let t = NetTransport::new();
    for url in [
        format!("https://127.0.0.1:{port}/"),
        format!("https://localhost:{port}/"),
        format!("https://[::1]:{port}/"),
    ] {
        let e = t.get(&url, &[], &LIMITS).unwrap_err();
        assert!(
            matches!(&e, HttpError::Refused(m) if m.contains("private or local")),
            "{url}: {e:?}"
        );
    }
    assert!(t
        .get(&format!("http://127.0.0.1:{port}/"), &[], &LIMITS)
        .is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
