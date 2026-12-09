//! Network layer, Brave `adblock` filter pipeline, and `redb` disk-backed persistence.

pub mod adblock_filter;
pub mod storage;

pub use adblock_filter::AdBlockInterceptor;
pub use storage::{now_epoch_secs, CachedResponse, DiskStore, PersistedCookie};

use browser_core::{
    BrowserError, BrowserPaths, InterceptDecision, Origin, OutgoingRequest, RequestInterceptor,
    ResourceKind,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkLogEntry {
    pub url: String,
    pub kind: ResourceKind,
    pub status: Option<u16>,
    pub from_cache: bool,
    pub blocked_by_adblock: bool,
    pub bytes: usize,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct FetchedDocument {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub from_cache: bool,
}

/// Centralized request pipeline inspecting every request before it touches HTML/CSS/JS parsers.
pub struct NetworkPipeline {
    client: reqwest::Client,
    pub adblock: Arc<AdBlockInterceptor>,
    pub store: Arc<DiskStore>,
    extra_interceptors: Mutex<Vec<Arc<dyn RequestInterceptor>>>,
    logs: Mutex<VecDeque<NetworkLogEntry>>,
    cache_hits: AtomicU64,
    network_fetches: AtomicU64,
}

impl NetworkPipeline {
    pub fn new(paths: &BrowserPaths) -> Result<Self, BrowserError> {
        paths.ensure_dirs()?;
        let adblock = Arc::new(AdBlockInterceptor::load_from_dir(&paths.filters_dir));
        let store = Arc::new(DiskStore::open(&paths.cache_db)?);
        let client = reqwest::Client::builder()
            .user_agent("TerminOS-Browser/0.1 (PureRust; UltraLowRAM)")
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::limited(8))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| BrowserError::Network(e.to_string()))?;

        Ok(Self {
            client,
            adblock,
            store,
            extra_interceptors: Mutex::new(Vec::new()),
            logs: Mutex::new(VecDeque::with_capacity(256)),
            cache_hits: AtomicU64::new(0),
            network_fetches: AtomicU64::new(0),
        })
    }

    pub fn add_interceptor(&self, interceptor: Arc<dyn RequestInterceptor>) {
        if let Ok(mut list) = self.extra_interceptors.lock() {
            list.push(interceptor);
        }
    }

    pub fn inspect_only(&self, req: &OutgoingRequest) -> InterceptDecision {
        if let Ok(list) = self.extra_interceptors.lock() {
            for item in list.iter() {
                if let b @ InterceptDecision::Block { .. } = item.inspect_request(req) {
                    return b;
                }
            }
        }
        self.adblock.inspect_request(req)
    }

    pub async fn fetch(
        &self,
        req: OutgoingRequest,
        bypass_cache: bool,
    ) -> Result<FetchedDocument, BrowserError> {
        self.fetch_with_body(req, bypass_cache, None, Vec::new())
            .await
    }

    pub async fn fetch_with_body(
        &self,
        req: OutgoingRequest,
        bypass_cache: bool,
        req_body: Option<Vec<u8>>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<FetchedDocument, BrowserError> {
        validate_outgoing_request(&req)?;

        // 1. Pre-parser AdBlock & Extension Request Interception
        if let InterceptDecision::Block { reason, filter_rule } = self.inspect_only(&req) {
            let full_reason = match filter_rule {
                Some(rule) => format!("{reason} [{rule}]"),
                None => reason.clone(),
            };
            self.push_log(NetworkLogEntry {
                url: req.url.clone(),
                kind: req.kind,
                status: None,
                from_cache: false,
                blocked_by_adblock: true,
                bytes: 0,
                reason: full_reason.clone(),
            });
            return Err(BrowserError::BlockedByPolicy(full_reason));
        }

        // 2. Disk-backed cache check (only for idempotent GET without request body)
        if !bypass_cache && req.method.eq_ignore_ascii_case("GET") && req_body.is_none() {
            if let Ok(Some(cached)) = self.store.get_cached_response(&req.url) {
                if cached.is_fresh() {
                    self.cache_hits.fetch_add(1, Ordering::Relaxed);
                    self.push_log(NetworkLogEntry {
                        url: req.url.clone(),
                        kind: req.kind,
                        status: Some(cached.status),
                        from_cache: true,
                        blocked_by_adblock: false,
                        bytes: cached.body.len(),
                        reason: "Served from redb disk cache".into(),
                    });
                    return Ok(FetchedDocument {
                        url: cached.url,
                        status: cached.status,
                        content_type: cached.content_type,
                        body: cached.body,
                        from_cache: true,
                    });
                }
            }
        }

        // 3. Inject persisted encrypted cookies for Origin + HTTP method + body + headers
        let origin = Origin::from_url(&req.url)?;
        let method_upper = req.method.to_ascii_uppercase();
        let mut builder = match method_upper.as_str() {
            "POST" => self.client.post(&req.url),
            "PUT" => self.client.put(&req.url),
            "DELETE" => self.client.delete(&req.url),
            "PATCH" => self.client.patch(&req.url),
            "HEAD" => self.client.head(&req.url),
            _ => self.client.get(&req.url),
        };
        if let Some(payload) = req_body {
            builder = builder.body(payload);
        }
        for (hk, hv) in extra_headers {
            builder = builder.header(hk, hv);
        }
        if let Ok(cookies) = self.store.get_cookies_for_origin(&origin) {
            let sendable: Vec<&PersistedCookie> = cookies
                .iter()
                .filter(|c| !c.secure || origin.scheme == "https")
                .collect();
            if !sendable.is_empty() {
                let header_val = sendable
                    .iter()
                    .map(|c| format!("{}={}", c.name, c.value))
                    .collect::<Vec<_>>()
                    .join("; ");
                builder = builder.header(reqwest::header::COOKIE, header_val);
            }
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| BrowserError::Network(e.to_string()))?;
        let final_url = resp.url().to_string();
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("text/html; charset=utf-8")
            .to_string();
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);

        // Extract and persist Set-Cookie headers encrypted on disk
        let parsed_cookies = parse_set_cookie_headers(resp.headers());
        if !parsed_cookies.is_empty() {
            let _ = self.store.set_cookies_for_origin(&origin, &parsed_cookies);
        }

        let body = resp
            .bytes()
            .await
            .map_err(|e| BrowserError::Network(e.to_string()))?
            .to_vec();
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(BrowserError::Network(format!(
                "Response exceeded {} MB safety cap",
                MAX_RESPONSE_BYTES / (1024 * 1024)
            )));
        }

        self.network_fetches.fetch_add(1, Ordering::Relaxed);

        if status == 200 && req.method.eq_ignore_ascii_case("GET") {
            let _ = self.store.put_cached_response(&CachedResponse {
                url: final_url.clone(),
                status,
                content_type: content_type.clone(),
                body: body.clone(),
                etag,
                stored_at_epoch_secs: now_epoch_secs(),
                ttl_secs: 3600,
            });
        }

        self.push_log(NetworkLogEntry {
            url: final_url.clone(),
            kind: req.kind,
            status: Some(status),
            from_cache: false,
            blocked_by_adblock: false,
            bytes: body.len(),
            reason: format!("{method_upper} over HTTPS/HTTP"),
        });

        Ok(FetchedDocument {
            url: final_url,
            status,
            content_type,
            body,
            from_cache: false,
        })
    }

    pub fn push_log(&self, entry: NetworkLogEntry) {
        if let Ok(mut logs) = self.logs.lock() {
            if logs.len() >= 250 {
                logs.pop_front();
            }
            logs.push_back(entry);
        }
    }

    pub fn recent_logs(&self) -> Vec<NetworkLogEntry> {
        self.logs
            .lock()
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn blocked_count(&self) -> u64 {
        self.adblock.blocked_count()
    }

    pub fn cache_hits(&self) -> u64 {
        self.cache_hits.load(Ordering::Relaxed)
    }

    pub fn network_fetches(&self) -> u64 {
        self.network_fetches.load(Ordering::Relaxed)
    }
}

fn validate_outgoing_request(req: &OutgoingRequest) -> Result<(), BrowserError> {
    let parsed = url::Url::parse(&req.url).map_err(|e| BrowserError::InvalidUrl(e.to_string()))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(BrowserError::BlockedByPolicy(format!(
                "Disallowed URL scheme: {other}"
            )));
        }
    }
    if let Some(host) = parsed.host_str() {
        let lower = host.to_ascii_lowercase();
        if lower == "169.254.169.254" || lower == "metadata.google.internal" {
            return Err(BrowserError::BlockedByPolicy(
                "Blocked cloud metadata SSRF target".into(),
            ));
        }
        // Block public web pages from probing private/loopback IPs
        let source_is_public = url::Url::parse(&req.source_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h != "localhost" && h != "127.0.0.1" && u.scheme() != "terminos"))
            .unwrap_or(false);
        if source_is_public && is_private_or_loopback(&lower) {
            return Err(BrowserError::BlockedByPolicy(
                "Blocked cross-origin private/loopback SSRF target".into(),
            ));
        }
    }
    Ok(())
}

fn is_private_or_loopback(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified(),
            std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
    }
    false
}

fn parse_set_cookie_headers(headers: &reqwest::header::HeaderMap) -> Vec<PersistedCookie> {
    let mut cookies = Vec::new();
    for val in headers.get_all(reqwest::header::SET_COOKIE) {
        if let Ok(raw) = val.to_str() {
            let mut parts = raw.split(';').map(str::trim);
            if let Some(name_val) = parts.next() {
                if let Some((name, value)) = name_val.split_once('=') {
                    let mut path = "/".to_string();
                    let mut http_only = false;
                    let mut secure = false;
                    for attr in parts {
                        let lower = attr.to_ascii_lowercase();
                        if lower == "httponly" {
                            http_only = true;
                        } else if lower == "secure" {
                            secure = true;
                        } else if let Some(p) = attr.strip_prefix("Path=").or_else(|| attr.strip_prefix("path=")) {
                            path = p.to_string();
                        }
                    }
                    cookies.push(PersistedCookie {
                        name: name.trim().to_string(),
                        value: value.trim().to_string(),
                        path,
                        http_only,
                        secure,
                    });
                }
            }
        }
    }
    cookies
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn test_dir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test_tmp")
            .join(name)
    }

    #[test]
    fn adblock_blocks_ads_youtube_telemetry_and_allows_content() {
        let dir = test_dir("net_adblock");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = BrowserPaths::from_root(dir.clone());
        let pipeline = NetworkPipeline::new(&paths).unwrap();

        let ad_req = OutgoingRequest {
            url: "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js".into(),
            source_url: "https://example.com/".into(),
            kind: ResourceKind::Script,
            method: "GET".into(),
        };
        assert!(matches!(
            pipeline.inspect_only(&ad_req),
            InterceptDecision::Block { .. }
        ));

        let yt_ad_req = OutgoingRequest {
            url: "https://www.youtube.com/api/stats/ads?adformat=1".into(),
            source_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
            kind: ResourceKind::XhrFetch,
            method: "GET".into(),
        };
        assert!(matches!(
            pipeline.inspect_only(&yt_ad_req),
            InterceptDecision::Block { .. }
        ));

        let clean_req = OutgoingRequest {
            url: "https://example.com/app.js".into(),
            source_url: "https://example.com/".into(),
            kind: ResourceKind::Script,
            method: "GET".into(),
        };
        assert_eq!(pipeline.inspect_only(&clean_req), InterceptDecision::Allow);
        assert_eq!(pipeline.blocked_count(), 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn redb_persists_http_cache_encrypted_cookies_and_local_storage_across_restarts() {
        let dir = test_dir("net_redb_persist");
        let _ = std::fs::remove_dir_all(&dir);
        let db_path = dir.join("data/terminos_store.redb");
        let origin = Origin::from_url("https://studio.terminos.dev/dashboard").unwrap();

        {
            let store = DiskStore::open(&db_path).unwrap();
            store
                .put_cached_response(&CachedResponse {
                    url: "https://studio.terminos.dev/main.css".into(),
                    status: 200,
                    content_type: "text/css".into(),
                    body: b"body { background: #060913; }".to_vec(),
                    etag: Some("\"v1\"".into()),
                    stored_at_epoch_secs: now_epoch_secs(),
                    ttl_secs: 3600,
                })
                .unwrap();

            let sample_token = format!("session-tok-{}", std::process::id());
            store
                .set_cookies_for_origin(
                    &origin,
                    &[PersistedCookie {
                        name: "session_id".into(),
                        value: sample_token.clone(),
                        path: "/".into(),
                        http_only: true,
                        secure: true,
                    }],
                )
                .unwrap();

            let mut ls = BTreeMap::new();
            ls.insert("theme".into(), "obsidian".into());
            store.set_local_storage(&origin, &ls).unwrap();
        }

        // Simulate browser restart by reopening the redb file from disk
        let reopened = DiskStore::open(&db_path).unwrap();
        let cached = reopened
            .get_cached_response("https://studio.terminos.dev/main.css")
            .unwrap()
            .unwrap();
        assert_eq!(cached.status, 200);
        assert!(cached.is_fresh());
        assert_eq!(cached.body, b"body { background: #060913; }");

        let cookies = reopened.get_cookies_for_origin(&origin).unwrap();
        assert_eq!(cookies.len(), 1);
        assert_eq!(cookies[0].name, "session_id");
        assert_eq!(cookies[0].value, format!("session-tok-{}", std::process::id()));

        let ls = reopened.get_local_storage(&origin).unwrap();
        assert_eq!(ls.get("theme").map(String::as_str), Some("obsidian"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fetch_serves_cached_asset_and_blocks_ad_before_http() {
        let dir = test_dir("net_pipeline_fetch");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = BrowserPaths::from_root(dir.clone());
        let pipeline = NetworkPipeline::new(&paths).unwrap();

        pipeline
            .store
            .put_cached_response(&CachedResponse {
                url: "https://cached.terminos.local/index.html".into(),
                status: 200,
                content_type: "text/html".into(),
                body: b"<h1>Zero-Copy Cached</h1>".to_vec(),
                etag: None,
                stored_at_epoch_secs: now_epoch_secs(),
                ttl_secs: 3600,
            })
            .unwrap();

        let res = pipeline
            .fetch(
                OutgoingRequest {
                    url: "https://cached.terminos.local/index.html".into(),
                    source_url: "terminos://home".into(),
                    kind: ResourceKind::Document,
                    method: "GET".into(),
                },
                false,
            )
            .await
            .unwrap();
        assert!(res.from_cache);
        assert_eq!(pipeline.cache_hits(), 1);

        let blocked = pipeline
            .fetch(
                OutgoingRequest {
                    url: "https://stats.g.doubleclick.net/collect".into(),
                    source_url: "https://example.com".into(),
                    kind: ResourceKind::XhrFetch,
                    method: "GET".into(),
                },
                false,
            )
            .await;
        assert!(matches!(blocked, Err(BrowserError::BlockedByPolicy(_))));
        assert_eq!(pipeline.blocked_count(), 1);

        // SSRF & unsafe scheme protection
        let ssrf = pipeline
            .fetch(
                OutgoingRequest {
                    url: "http://169.254.169.254/latest/meta-data/".into(),
                    source_url: "https://untrusted.example/".into(),
                    kind: ResourceKind::XhrFetch,
                    method: "GET".into(),
                },
                false,
            )
            .await;
        assert!(matches!(ssrf, Err(BrowserError::BlockedByPolicy(_))));

        let js_scheme = pipeline
            .fetch(
                OutgoingRequest {
                    url: "javascript:alert(1)".into(),
                    source_url: "https://untrusted.example/".into(),
                    kind: ResourceKind::Document,
                    method: "GET".into(),
                },
                false,
            )
            .await;
        assert!(matches!(js_scheme, Err(BrowserError::BlockedByPolicy(_))));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fetch_with_body_submits_post_form_persists_cookies_and_follows_redirect() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = test_dir("net_post_redirect");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = BrowserPaths::from_root(dir.clone());
        let pipeline = NetworkPipeline::new(&paths).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                if req_str.starts_with("POST /session") {
                    assert!(req_str.contains("login=alice") && req_str.contains("commit=Sign+in"));
                    let resp = "HTTP/1.1 302 Found\r\nLocation: /welcome\r\nSet-Cookie: user_session=tok_abc; Path=/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else if req_str.starts_with("GET /welcome") {
                    assert!(req_str.contains("user_session=tok_abc"));
                    let body = "<html><title>Signed In</title><h1>Welcome alice</h1></html>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let origin_url = format!("http://{addr}/login");
        let post_url = format!("http://{addr}/session");
        let doc = pipeline
            .fetch_with_body(
                OutgoingRequest {
                    url: post_url,
                    source_url: origin_url.clone(),
                    kind: ResourceKind::Document,
                    method: "POST".into(),
                },
                true,
                Some(b"login=alice&commit=Sign+in".to_vec()),
                vec![
                    ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
                    ("Origin".into(), format!("http://{addr}")),
                    ("Referer".into(), origin_url),
                ],
            )
            .await
            .unwrap();

        server.await.unwrap();
        assert_eq!(doc.status, 200);
        assert!(doc.url.ends_with("/welcome"));
        assert!(String::from_utf8_lossy(&doc.body).contains("Welcome alice"));

        let _ = std::fs::remove_dir_all(dir);
    }
}
