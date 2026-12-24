//! A small HTTPS client for Xiaomi's account servers: rustls with the
//! system's trusted roots, a cookie jar, redirects followed by hand.
//!
//! Only used during sign-in and certificate renewal; transfers never touch
//! these servers.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::Request;
use hyper::http::Uri;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;

use crate::{Error, Result};

const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;

#[derive(Clone, Debug)]
struct Cookie {
    /// Lower case, without a leading dot.
    domain: String,
    host_only: bool,
    name: String,
    value: String,
}

impl Cookie {
    fn matches(&self, host: &str) -> bool {
        host == self.domain || (!self.host_only && host.ends_with(&format!(".{}", self.domain)))
    }
}

pub(crate) struct Response {
    pub status: u16,
    pub body: Bytes,
}

pub(crate) struct Http {
    tls: Arc<rustls::ClientConfig>,
    jar: Mutex<Vec<Cookie>>,
}

fn http_error(what: impl std::fmt::Display) -> Error {
    // Never include URLs: sign-in URLs carry short-lived secrets.
    Error::Protocol(format!("Xiaomi account request failed: {what}"))
}

/// Percent-encode everything but RFC 3986 unreserved characters.
pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn query(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The JSON of a Xiaomi account reply, without its `&&&START&&&` prefix.
pub(crate) fn json(body: &[u8]) -> Result<serde_json::Value> {
    let body = body.strip_prefix(b"&&&START&&&").unwrap_or(body);
    serde_json::from_slice(body).map_err(|_| http_error("unreadable reply"))
}

fn resolve(base: &Uri, location: &str) -> Result<Uri> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return location.parse().map_err(|_| http_error("bad redirect"));
    }
    let authority = base.authority().ok_or_else(|| http_error("bad URL"))?;
    let scheme = base.scheme_str().unwrap_or("https");
    let path = if location.starts_with('/') {
        location.to_owned()
    } else {
        let dir = base.path().rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        format!("{dir}/{location}")
    };
    format!("{scheme}://{authority}{path}")
        .parse()
        .map_err(|_| http_error("bad redirect"))
}

impl Http {
    /// Trust the roots the operating system trusts.
    pub fn new() -> Result<Self> {
        let mut roots = rustls::RootCertStore::empty();
        let found = rustls_native_certs::load_native_certs();
        for cert in found.certs {
            let _ = roots.add(cert);
        }
        if roots.is_empty() {
            return Err(Error::Tls(
                "no trusted root certificates on this system".into(),
            ));
        }
        Ok(Self::with_roots(roots))
    }

    pub fn with_roots(roots: rustls::RootCertStore) -> Self {
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        Self {
            tls: Arc::new(tls),
            jar: Mutex::new(Vec::new()),
        }
    }

    /// Another client with the same trust and an empty cookie jar.
    #[cfg(test)]
    pub fn fresh(&self) -> Self {
        Self {
            tls: self.tls.clone(),
            jar: Mutex::new(Vec::new()),
        }
    }

    /// The value of the first cookie called `name`, from any host.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.jar
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.value.clone())
    }

    fn cookie_header(&self, host: &str) -> Option<String> {
        let jar = self.jar.lock().unwrap();
        let pairs: Vec<String> = jar
            .iter()
            .filter(|c| c.matches(host))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }

    fn store(&self, host: &str, header: &str) {
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.trim().split_once('=')) else {
            return;
        };
        let mut domain = host.to_ascii_lowercase();
        let mut host_only = true;
        let mut expired = false;
        for attr in parts {
            let (key, val) = attr.trim().split_once('=').unwrap_or((attr.trim(), ""));
            if key.eq_ignore_ascii_case("domain") {
                let d = val.trim_start_matches('.').to_ascii_lowercase();
                // Only accept the host itself or one of its parents.
                if !d.is_empty() && (domain == d || domain.ends_with(&format!(".{d}"))) {
                    domain = d;
                    host_only = false;
                }
            } else if key.eq_ignore_ascii_case("max-age")
                && (val.trim().starts_with('-') || val.trim() == "0")
            {
                expired = true;
            }
        }
        let mut jar = self.jar.lock().unwrap();
        jar.retain(|c| !(c.name == name && c.domain == domain));
        if !expired && value != "EXPIRED" {
            jar.push(Cookie {
                domain,
                host_only,
                name: name.to_owned(),
                value: value.to_owned(),
            });
        }
    }

    pub async fn get(&self, url: &str, timeout: Duration) -> Result<Response> {
        self.request("GET", url, &[], None, timeout).await
    }

    /// One request, following redirects (POST becomes GET after 301–303).
    pub async fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<String>,
        timeout: Duration,
    ) -> Result<Response> {
        let mut uri: Uri = url.parse().map_err(|_| http_error("bad URL"))?;
        let mut method = method.to_owned();
        let mut body = body;
        for _ in 0..=MAX_REDIRECTS {
            let (status, location, bytes) =
                tokio::time::timeout(timeout, self.once(&method, &uri, headers, body.clone()))
                    .await
                    .map_err(|_| Error::Protocol("Xiaomi account request timed out".into()))??;
            match (status, location) {
                (301..=303 | 307 | 308, Some(location)) => {
                    uri = resolve(&uri, &location)?;
                    if status <= 303 {
                        method = "GET".into();
                        body = None;
                    }
                }
                _ => {
                    return Ok(Response {
                        status,
                        body: bytes,
                    });
                }
            }
        }
        Err(http_error("too many redirects"))
    }

    async fn once(
        &self,
        method: &str,
        uri: &Uri,
        headers: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<(u16, Option<String>, Bytes)> {
        if uri.scheme_str() != Some("https") {
            return Err(http_error("only HTTPS is allowed"));
        }
        let host = uri.host().ok_or_else(|| http_error("bad URL"))?.to_owned();
        let port = uri.port_u16().unwrap_or(443);
        let tcp = tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| http_error(format!("cannot connect: {e}")))?;
        let name = ServerName::try_from(host.clone()).map_err(|_| http_error("bad host"))?;
        let tls = TlsConnector::from(self.tls.clone())
            .connect(name, tcp)
            .await
            .map_err(|e| Error::Tls(e.to_string()))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .map_err(http_error)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let authority = uri.authority().map(|a| a.as_str()).unwrap_or(&host);
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", authority)
            .header("accept", "*/*");
        let mut has_cookie = false;
        for (name, value) in headers {
            has_cookie |= name.eq_ignore_ascii_case("cookie");
            request = request.header(*name, *value);
        }
        if !has_cookie && let Some(cookies) = self.cookie_header(&host) {
            request = request.header("cookie", cookies);
        }
        let request = request
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .map_err(http_error)?;
        let response = sender.send_request(request).await.map_err(http_error)?;
        for value in response.headers().get_all("set-cookie") {
            if let Ok(value) = value.to_str() {
                self.store(&host, value);
            }
        }
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = Limited::new(response.into_body(), MAX_BODY)
            .collect()
            .await
            .map_err(|_| http_error("reply too large or cut off"))?
            .to_bytes();
        Ok((status, location, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_follow_their_domain() {
        let http = Http::with_roots(rustls::RootCertStore::empty());
        http.store(
            "account.xiaomi.com",
            "passToken=a; Domain=.xiaomi.com; Path=/",
        );
        http.store("account.xiaomi.com", "local=b; Path=/");
        http.store("sts.api.io.mi.com", "serviceToken=c; Domain=evil.com");
        assert_eq!(
            http.cookie_header("api.xiaomi.com").as_deref(),
            Some("passToken=a")
        );
        assert_eq!(
            http.cookie_header("account.xiaomi.com").as_deref(),
            Some("passToken=a; local=b")
        );
        // A foreign Domain attribute is ignored: the cookie stays with its host.
        assert_eq!(
            http.cookie_header("sts.api.io.mi.com").as_deref(),
            Some("serviceToken=c")
        );
        assert_eq!(http.cookie_header("evil.com"), None);
        http.store("account.xiaomi.com", "local=x; Max-Age=0");
        assert_eq!(
            http.cookie_header("account.xiaomi.com").as_deref(),
            Some("passToken=a")
        );
    }

    #[test]
    fn redirects_and_escaping() {
        let base: Uri = "https://a.example/x/y?z=1".parse().unwrap();
        assert_eq!(
            resolve(&base, "/p?q").unwrap().to_string(),
            "https://a.example/p?q"
        );
        assert_eq!(
            resolve(&base, "w").unwrap().to_string(),
            "https://a.example/x/w"
        );
        assert_eq!(
            resolve(&base, "https://b.example/").unwrap().to_string(),
            "https://b.example/"
        );
        assert_eq!(escape("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(json(b"&&&START&&&{\"code\":0}").unwrap()["code"], 0);
    }
}
