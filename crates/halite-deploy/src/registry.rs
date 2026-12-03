//! A small client for container registries (the OCI distribution API): lists an image
//! repository's tags, following the standard token challenge (anonymous, or with stored
//! credentials) and pagination. Works with GHCR, Docker Hub, Forgejo and other
//! registries implementing `/v2/<name>/tags/list`.
//!
//! HTTPS only, except `http://` for loopback addresses (tests and local registries).

use std::fmt::Write as _;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Request, StatusCode, header};
use halite_deploy_proto::Version;
use http_body_util::{BodyExt, Empty, Limited};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde::Deserialize;

/// Longest a registry request may take.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Most tag pages followed per repository.
pub const MAX_PAGES: usize = 20;
/// Largest response body read.
const MAX_BODY: usize = 2 * 1024 * 1024;

/// A parsed image repository reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    /// `https` (or `http` for loopback).
    pub scheme: &'static str,
    /// The registry host (and port) to talk to.
    pub host: String,
    /// The repository path.
    pub path: String,
    /// The host credentials are stored under (as written, e.g. `docker.io`).
    pub credentials_host: String,
}

impl ImageRef {
    /// Parses `registry/path` (or `http://127.0.0.1:port/path`); `docker.io` images use
    /// Docker Hub's API host, with `library/` for official images.
    #[must_use]
    pub fn parse(image: &str) -> Option<Self> {
        let (scheme, rest) = match image.strip_prefix("http://") {
            Some(rest) => ("http", rest),
            None => ("https", image.strip_prefix("https://").unwrap_or(image)),
        };
        let (host, path) = rest.split_once('/')?;
        if host.is_empty() || path.is_empty() || path.contains("..") {
            return None;
        }
        if scheme == "http" {
            let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
            if !matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
                return None;
            }
        }
        let credentials_host = host.to_owned();
        let (host, path) = if host == "docker.io" {
            let path = if path.contains('/') { path.to_owned() } else { format!("library/{path}") };
            ("registry-1.docker.io".to_owned(), path)
        } else {
            (host.to_owned(), path.to_owned())
        };
        Some(Self { scheme, host, path, credentials_host })
    }
}

/// Listing tags failed.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// The image reference is unusable.
    #[error("{0:?} isn't an image repository like ghcr.io/owner/name")]
    BadImage(String),
    /// The request failed or timed out.
    #[error("{host}: {message}")]
    Request {
        /// The registry.
        host: String,
        /// What went wrong.
        message: String,
    },
    /// The registry answered with an error.
    #[error("{host} answered {status} for {path}{hint}")]
    Status {
        /// The registry.
        host: String,
        /// The repository.
        path: String,
        /// The HTTP status.
        status: StatusCode,
        /// A hint for common cases.
        hint: &'static str,
    },
}

/// HTTPS client for registries.
#[derive(Clone)]
pub struct RegistryClient {
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
}

impl std::fmt::Debug for RegistryClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistryClient")
    }
}

impl Default for RegistryClient {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
struct TagList {
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    token: Option<String>,
    access_token: Option<String>,
}

/// The parameters of a `WWW-Authenticate: Bearer …` challenge.
fn bearer_challenge(value: &str) -> Option<(String, Option<String>, Option<String>)> {
    let rest = value.strip_prefix("Bearer ").or_else(|| value.strip_prefix("bearer "))?;
    let (mut realm, mut service, mut scope) = (None, None, None);
    for part in rest.split(',') {
        let (k, v) = part.trim().split_once('=')?;
        let v = v.trim_matches('"').to_owned();
        match k {
            "realm" => realm = Some(v),
            "service" => service = Some(v),
            "scope" => scope = Some(v),
            _ => {}
        }
    }
    Some((realm?, service, scope))
}

/// The `rel="next"` target of a `Link` header, if any.
fn next_link(value: &str) -> Option<String> {
    value.split(',').find(|l| l.contains("rel=\"next\"")).and_then(|l| {
        let start = l.find('<')? + 1;
        let end = l.find('>')?;
        Some(l[start..end].to_owned())
    })
}

fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn basic(user: &str, secret: &str) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let input = format!("{user}:{secret}").into_bytes();
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    format!("Basic {out}")
}

impl RegistryClient {
    /// A client using the system's CA certificates.
    ///
    /// # Panics
    /// If the system's CA store can't be loaded at all.
    #[must_use]
    pub fn new() -> Self {
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
            .expect("system CA certificates")
            .https_or_http()
            .enable_http1()
            .build();
        Self { client: Client::builder(TokioExecutor::new()).build(https) }
    }

    async fn get(
        &self,
        url: &str,
        auth: Option<&str>,
        host: &str,
    ) -> Result<(StatusCode, axum::http::HeaderMap, Bytes), RegistryError> {
        let err = |m: String| RegistryError::Request { host: host.to_owned(), message: m };
        let mut req = Request::get(url)
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, "halite-deploy");
        if let Some(a) = auth {
            req = req.header(header::AUTHORIZATION, a);
        }
        let req = req.body(Empty::<Bytes>::new()).map_err(|e| err(e.to_string()))?;
        let resp = tokio::time::timeout(REQUEST_TIMEOUT, self.client.request(req))
            .await
            .map_err(|_| err("timed out".into()))?
            .map_err(|e| err(e.to_string()))?;
        let (parts, body) = resp.into_parts();
        let bytes = tokio::time::timeout(REQUEST_TIMEOUT, Limited::new(body, MAX_BODY).collect())
            .await
            .map_err(|_| err("timed out reading the answer".into()))?
            .map_err(|e| err(e.to_string()))?
            .to_bytes();
        Ok((parts.status, parts.headers, bytes))
    }

    /// Every tag of an image repository.
    ///
    /// # Errors
    /// [`RegistryError`] for bad references, network problems or error answers.
    pub async fn tags(
        &self,
        image: &str,
        credentials: Option<(&str, &str)>,
    ) -> Result<Vec<String>, RegistryError> {
        let r = ImageRef::parse(image).ok_or_else(|| RegistryError::BadImage(image.to_owned()))?;
        let base = format!("{}://{}", r.scheme, r.host);
        let mut url = format!("{base}/v2/{}/tags/list?n=1000", r.path);
        let mut auth: Option<String> = credentials.map(|(u, s)| basic(u, s));
        let mut tried_token = false;
        let mut tags = Vec::new();
        let mut pages = 0;
        loop {
            let (status, headers, body) = self.get(&url, auth.as_deref(), &r.host).await?;
            if status == StatusCode::UNAUTHORIZED && !tried_token {
                tried_token = true;
                let challenge =
                    headers.get(header::WWW_AUTHENTICATE).and_then(|v| v.to_str().ok()).unwrap_or("");
                if let Some((realm, service, scope)) = bearer_challenge(challenge) {
                    let mut token_url = format!("{realm}?");
                    if let Some(s) = service {
                        let _ = write!(token_url, "service={}&", percent(&s));
                    }
                    let scope = scope.unwrap_or_else(|| format!("repository:{}:pull", r.path));
                    let _ = write!(token_url, "scope={}", percent(&scope));
                    let basic_auth = credentials.map(|(u, s)| basic(u, s));
                    let (ts, _, tb) = self.get(&token_url, basic_auth.as_deref(), &r.host).await?;
                    if !ts.is_success() {
                        return Err(RegistryError::Status {
                            host: r.host,
                            path: r.path,
                            status: ts,
                            hint: " (getting an access token; check the registry credentials)",
                        });
                    }
                    let answer: TokenAnswer =
                        serde_json::from_slice(&tb).map_err(|e| RegistryError::Request {
                            host: r.host.clone(),
                            message: format!("bad token answer: {e}"),
                        })?;
                    let token =
                        answer.token.or(answer.access_token).ok_or_else(|| RegistryError::Request {
                            host: r.host.clone(),
                            message: "the token answer had no token".into(),
                        })?;
                    auth = Some(format!("Bearer {token}"));
                }
                continue;
            }
            if !status.is_success() {
                let hint = match status {
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        " (private image? add credentials with `halite-deploy registry login`)"
                    }
                    // With credentials, a 404 means the repository has no image yet (e.g. no
                    // release has been built); without, it may also be private.
                    StatusCode::NOT_FOUND if credentials.is_some() => {
                        " (nothing published there yet: has a release been built?)"
                    }
                    StatusCode::NOT_FOUND => {
                        " (nothing published there yet, or private: add credentials with `halite-deploy registry login`)"
                    }
                    _ => "",
                };
                return Err(RegistryError::Status { host: r.host, path: r.path, status, hint });
            }
            let list: TagList = serde_json::from_slice(&body).map_err(|e| RegistryError::Request {
                host: r.host.clone(),
                message: format!("bad tag list: {e}"),
            })?;
            tags.extend(list.tags.unwrap_or_default());
            pages += 1;
            let next = headers.get(header::LINK).and_then(|v| v.to_str().ok()).and_then(next_link);
            match next {
                Some(n) if pages < MAX_PAGES => {
                    url = if n.starts_with("http") { n } else { format!("{base}{n}") }
                }
                _ => break,
            }
        }
        Ok(tags)
    }
}

/// The releases (`vX.Y.Z` tags, and `vX.Y.Z-rc.N` candidates) present in every one of the
/// tag lists, newest first: a version is only deployable if all of a project's images
/// have it. Callers drop candidates for projects that don't accept them.
#[must_use]
pub fn deployable(lists: &[Vec<String>]) -> Vec<Version> {
    let Some((first, rest)) = lists.split_first() else { return Vec::new() };
    let mut versions: Vec<Version> = first
        .iter()
        .filter(|t| rest.iter().all(|other| other.contains(t)))
        .filter_map(|t| t.parse().ok())
        .collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));
    versions.dedup();
    versions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_references() {
        let g = ImageRef::parse("ghcr.io/42-unix-club/vclubroom-backend").unwrap();
        assert_eq!(
            (g.scheme, g.host.as_str(), g.path.as_str()),
            ("https", "ghcr.io", "42-unix-club/vclubroom-backend")
        );
        let d = ImageRef::parse("docker.io/nginx").unwrap();
        assert_eq!(
            (d.host.as_str(), d.path.as_str(), d.credentials_host.as_str()),
            ("registry-1.docker.io", "library/nginx", "docker.io")
        );
        assert_eq!(ImageRef::parse("http://127.0.0.1:5000/a/b").unwrap().scheme, "http");
        assert!(ImageRef::parse("http://evil.example/a/b").is_none(), "plain HTTP only for loopback");
        assert!(ImageRef::parse("nginx").is_none());
        assert!(ImageRef::parse("ghcr.io/../etc").is_none());
    }

    #[test]
    fn challenges_links_and_auth_headers() {
        let c = bearer_challenge(
            r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:a/b:pull""#,
        )
        .unwrap();
        assert_eq!(
            c,
            ("https://ghcr.io/token".into(), Some("ghcr.io".into()), Some("repository:a/b:pull".into()))
        );
        assert!(bearer_challenge("Basic realm=\"x\"").is_none());
        assert_eq!(
            next_link(r#"</v2/a/tags/list?n=2&last=v1.0.1>; rel="next""#).as_deref(),
            Some("/v2/a/tags/list?n=2&last=v1.0.1")
        );
        assert_eq!(next_link(r#"<x>; rel="prev""#), None);
        assert_eq!(basic("user", "pass"), "Basic dXNlcjpwYXNz");
        assert_eq!(percent("repository:a/b:pull"), "repository%3Aa%2Fb%3Apull");
    }

    #[test]
    fn only_releases_in_every_image_are_deployable() {
        let backend =
            vec!["v1.0.0".into(), "v1.2.0".into(), "v1.10.0".into(), "latest".into(), "main-abc".into()];
        let proxy = vec!["v1.2.0".into(), "v1.10.0".into(), "v1.0.0-rc1".into()];
        let v: Vec<String> = deployable(&[backend, proxy]).iter().map(ToString::to_string).collect();
        assert_eq!(v, ["v1.10.0", "v1.2.0"]);
        assert_eq!(deployable(&[]), vec![]);
    }
}
