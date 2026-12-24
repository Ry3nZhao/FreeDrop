//! Sign-in and certificate issuance against a local stand-in for Xiaomi's
//! account and device identity servers (HTTPS on 127.0.0.1).

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use data_encoding::BASE64;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use ring::digest::{SHA256, digest};
use tokio_util::sync::CancellationToken;

use super::account::{self, Account, Endpoints, QrLogin, Region};
use super::http::Http;

const SECURITY: &[u8; 16] = b"0123456789abcdef";
const TOKEN: &str = "tok/en+==";

struct Fake {
    origin: String,
    ca: rcgen::Issuer<'static, rcgen::KeyPair>,
    ca_pem: String,
    /// The CSR subjects seen, to check them.
    subjects: Mutex<Vec<String>>,
    /// Whether the phone has "scanned" yet.
    scanned: Mutex<bool>,
}

fn form(body: &[u8]) -> HashMap<String, String> {
    fn unescape(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (unescape(k), unescape(v)))
        .collect()
}

fn gcm(key: &[u8], data: &[u8], open: bool) -> Vec<u8> {
    use ring::aead::*;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).unwrap());
    if open {
        let nonce = Nonce::try_assume_unique_for_key(&data[..12]).unwrap();
        let mut buf = data[12..].to_vec();
        key.open_in_place(nonce, Aad::empty(), &mut buf)
            .unwrap()
            .to_vec()
    } else {
        let iv = [9u8; 12];
        let mut buf = data.to_vec();
        let tag = key
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut buf)
            .unwrap();
        [&iv[..], &buf, tag.as_ref()].concat()
    }
}

impl Fake {
    fn reply(&self, req: &Request<Bytes>) -> Response<Full<Bytes>> {
        let path = req.uri().path();
        let ok = |body: String| Response::new(Full::new(Bytes::from(body)));
        match path {
            "/pass/serviceLogin" => ok(
                "&&&START&&&{\"sid\":\"miconnect\",\"qs\":\"%3Fsid\",\"callback\":\"https://cb\",\"serviceParam\":\"{}\",\"_sign\":\"s/ig=\"}".into(),
            ),
            "/longPolling/loginUrl" => {
                let q = form(req.uri().query().unwrap_or_default().as_bytes());
                assert_eq!(q["_sign"], "s/ig=");
                assert_eq!(q["_locale"], "zh_CN");
                ok(format!(
                    "{{\"code\":0,\"qr\":\"{0}/qr.png\",\"lp\":\"{0}/lp\",\"timeout\":60,\"loginUrl\":\"https://qr\"}}",
                    self.origin
                ))
            }
            "/qr.png" => ok("\u{89}PNG fake".into()),
            "/lp" => {
                *self.scanned.lock().unwrap() = true;
                ok(format!(
                    "{{\"code\":0,\"userId\":10086,\"cUserId\":\"cu\",\"ssecurity\":\"{}\",\"location\":\"{}/sts?d=1\"}}",
                    BASE64.encode(SECURITY),
                    self.origin
                ))
            }
            "/sts" => Response::builder()
                .status(302)
                .header("location", "/done")
                .header("set-cookie", format!("serviceToken={TOKEN}; Path=/"))
                .body(Full::new(Bytes::new()))
                .unwrap(),
            "/done" => ok("ok".into()),
            _ if path.starts_with("/app/appgateway/") => self.idm(req),
            _ => Response::builder()
                .status(404)
                .body(Full::new(Bytes::new()))
                .unwrap(),
        }
    }

    fn idm(&self, req: &Request<Bytes>) -> Response<Full<Bytes>> {
        let cookie = req.headers()["cookie"].to_str().unwrap();
        assert!(
            cookie.contains(&format!("serviceToken={TOKEN}")),
            "{cookie}"
        );
        let f = form(req.body());
        let nonce = BASE64.decode(f["_nonce"].as_bytes()).unwrap();
        assert_eq!(nonce.len(), 12);
        let key = digest(&SHA256, &[&SECURITY[..], &nonce].concat())
            .as_ref()
            .to_vec();
        let path = req.uri().path().strip_prefix("/app").unwrap();
        let expected = BASE64.encode(
            digest(
                &SHA256,
                format!(
                    "POST&{path}&data={}&rc4_hash__={}&{}",
                    f["data"],
                    f["rc4_hash__"],
                    BASE64.encode(&key)
                )
                .as_bytes(),
            )
            .as_ref(),
        );
        assert_eq!(f["signature"], expected);
        let data = gcm(&key, &BASE64.decode(f["data"].as_bytes()).unwrap(), true);
        let result = if path.ends_with("/lv2Cert") {
            assert_eq!(data, b"{}");
            serde_json::json!({ "cert": self.ca_pem })
        } else {
            let request: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(request["deviceType"], 4);
            let csr =
                rcgen::CertificateSigningRequestParams::from_pem(request["csr"].as_str().unwrap())
                    .unwrap();
            let subject = match csr
                .params
                .distinguished_name
                .get(&rcgen::DnType::CommonName)
            {
                Some(rcgen::DnValue::Utf8String(s)) => s.clone(),
                other => panic!("common name {other:?}"),
            };
            self.subjects.lock().unwrap().push(subject);
            let cert = csr.signed_by(&self.ca).unwrap();
            serde_json::json!({ "cert": cert.pem() })
        };
        let reply =
            serde_json::to_vec(&serde_json::json!({ "code": 0, "result": result })).unwrap();
        Response::new(Full::new(Bytes::from(
            BASE64.encode(&gcm(&key, &reply, false)),
        )))
    }
}

async fn fake() -> (Arc<Fake>, Http) {
    let server_key = rcgen::KeyPair::generate().unwrap();
    let server_cert = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
        .unwrap()
        .self_signed(&server_key)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(server_cert.der().clone()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![server_cert.der().clone()],
        rustls::pki_types::PrivateKeyDer::try_from(server_key.serialize_der()).unwrap(),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );

    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "account CA");
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let fake = Arc::new(Fake {
        origin,
        ca_pem: ca_cert.pem(),
        ca: rcgen::Issuer::new(ca_params, ca_key),
        subjects: Mutex::new(Vec::new()),
        scanned: Mutex::new(false),
    });
    let served = fake.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            let served = served.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let service =
                    hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                        let served = served.clone();
                        async move {
                            let (parts, body) = req.into_parts();
                            let body = body.collect().await.unwrap().to_bytes();
                            Ok::<_, Infallible>(served.reply(&Request::from_parts(parts, body)))
                        }
                    });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });
    (fake, Http::with_roots(roots))
}

fn roots_of(http: &Http) -> Http {
    http.fresh()
}

#[tokio::test]
async fn sign_in_register_and_check_peers() {
    let (fake, http) = fake().await;
    let endpoints = Endpoints {
        account: fake.origin.clone(),
        idm: Some(fake.origin.clone()),
    };
    let register_http = roots_of(&http);
    let login = QrLogin::begin_with(http, endpoints.clone(), Region::Cn, "zh-CN")
        .await
        .unwrap();
    assert!(login.image.starts_with("\u{89}PNG".as_bytes()));
    assert_eq!(login.login_url.as_deref(), Some("https://qr"));
    let credentials = login.wait(CancellationToken::new()).await.unwrap();
    assert!(*fake.scanned.lock().unwrap());
    assert_eq!(credentials.user_id, "10086");
    assert_eq!(credentials.service_token, TOKEN);
    assert!(!format!("{credentials:?}").contains(TOKEN));

    let dir = tempfile::tempdir().unwrap();
    let account = Account::register_with(&register_http, dir.path(), &endpoints, &credentials)
        .await
        .unwrap();
    assert_eq!(account.uid, "10086");
    assert_eq!(
        fake.subjects.lock().unwrap()[0],
        account::device_subject("10086", &account.device_id, 4)
    );
    assert!(account.expires() > 0);

    // It loads again, with the same device.
    let loaded = Account::load(dir.path()).unwrap().unwrap();
    assert_eq!(loaded.device_id, account.device_id);
    assert_eq!(loaded.short_id().len(), 8);
    // Renewing keeps the device ID and key.
    let again = Account::register_with(
        &roots_of(&register_http),
        dir.path(),
        &endpoints,
        &credentials,
    )
    .await
    .unwrap();
    assert_eq!(again.device_id, account.device_id);
    assert_eq!(again.private_key(), account.private_key());
    // The secrets are not stored in clear text on Windows (DPAPI).
    #[cfg(windows)]
    {
        let raw = std::fs::read(dir.path().join("credentials.bin")).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains(TOKEN));
    }

    // A phone of the same account, as Xiaomi would certify it.
    let phone = |uid: &str, device_type: u32| {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name.push(
            rcgen::DnType::CommonName,
            rcgen::DnValue::Utf8String(account::device_subject(uid, "phone-1", device_type)),
        );
        params.signed_by(&key, &fake.ca).unwrap().der().to_vec()
    };
    let short = loaded.check_peer(&phone("10086", 1), 1, None).unwrap();
    assert_eq!(short.len(), 8);
    assert!(
        loaded
            .check_peer(&phone("10086", 1), 1, Some(&short))
            .is_ok()
    );
    assert!(
        loaded
            .check_peer(&phone("10086", 1), 1, Some("00000000"))
            .is_err()
    );
    // Another account, another device type, or another issuer: refused.
    assert!(loaded.check_peer(&phone("99999", 1), 1, None).is_err());
    assert!(loaded.check_peer(&phone("10086", 3), 1, None).is_err());
    let stranger = {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name.push(
            rcgen::DnType::CommonName,
            rcgen::DnValue::Utf8String(account::device_subject("10086", "phone-1", 1)),
        );
        params.self_signed(&key).unwrap().der().to_vec()
    };
    assert!(loaded.check_peer(&stranger, 1, None).is_err());

    // Signing out removes everything.
    Account::forget(dir.path()).unwrap();
    assert!(Account::load(dir.path()).unwrap().is_none());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn masking() {
    assert_eq!(super::mask("1234567890"), "12******90");
    assert_eq!(super::mask("123"), "***");
}
