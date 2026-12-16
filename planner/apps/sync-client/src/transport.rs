use super::{Commit, Meta, Page, Result, Submission, SyncHalt};
use reqwest::{
    blocking::{Client, ClientBuilder, Response},
    header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE},
    redirect::Policy,
    tls::Version,
    Certificate, StatusCode, Url,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{io::Read, net::SocketAddr, path::Path, time::Duration};
use zeroize::Zeroizing;

const MAX_REPLY: u64 = 6 * 1024 * 1024;
pub(super) const MAX_CA: u64 = 128 * 1024;

/// Trust is explicitly chosen by the caller. Never load certificates from a
/// server response or skip name, chain, signature or time validity checks.
pub enum HttpsTrust<'a> {
    /// Rustls's bundled Mozilla WebPKI roots. No Android system-store changes.
    WebPki,
    /// Only the caller's out-of-band provisioned PEM trust anchors, not WebPKI.
    CustomCaOnly(&'a [u8]),
}

#[derive(Clone)]
pub struct SyncApi {
    client: Client,
    base: Url,
    auth: HeaderValue,
}

impl SyncApi {
    /// Call on an I/O worker, never the Android UI thread. The origin is
    /// validated before the callback is invoked. It must come from trusted app
    /// settings, not synced task text. The callback supplies the replica token
    /// in memory; acquisition, Keystore encryption, revocation and rotation are
    /// the caller's responsibilities.
    pub fn https(
        origin: &str,
        trust: HttpsTrust<'_>,
        credential: impl FnOnce() -> Result<String>,
    ) -> Result<Self> {
        let base = https_base(origin)?;
        let builder = common_builder()
            .use_rustls_tls()
            .https_only(true)
            .min_tls_version(Version::TLS_1_2);
        let builder = match trust {
            HttpsTrust::WebPki => builder,
            HttpsTrust::CustomCaOnly(pem) => {
                if pem.is_empty() || pem.len() as u64 > MAX_CA {
                    return Err("private CA bundle is empty or too large".into());
                }
                let certs = Certificate::from_pem_bundle(pem)
                    .map_err(|_| "invalid private CA PEM bundle")?;
                if certs.is_empty() || certs.len() > 16 {
                    return Err(
                        "private CA bundle must contain between 1 and 16 certificates".into(),
                    );
                }
                certs
                    .into_iter()
                    .fold(builder.tls_built_in_root_certs(false), |b, ca| {
                        b.add_root_certificate(ca)
                    })
            }
        };
        let client = builder
            .build()
            .map_err(|_| "could not create verified TLS client")?;
        let token = Zeroizing::new(credential().map_err(|_| "replica credential unavailable")?);
        Ok(Self {
            client,
            base,
            auth: bearer(token.trim())?,
        })
    }

    /// Insecure HTTP is intentionally limited to explicit loopback testing.
    /// Applications should use the verified HTTPS constructor, never this one.
    pub fn fixture_loopback(addr: SocketAddr, token: &str) -> Result<Self> {
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err("HTTP fixture requires a nonzero loopback port".into());
        }
        Ok(Self {
            client: common_builder().build()?,
            base: Url::parse(&format!("http://{addr}/v1/"))?,
            auth: bearer(token.trim())?,
        })
    }

    pub(super) fn meta(&self) -> Result<Meta> {
        self.get("meta", None)
    }

    pub(super) fn changes(&self, cursor: Option<&str>) -> Result<Page> {
        self.get("changes", cursor)
    }

    fn get<T: DeserializeOwned>(&self, endpoint: &str, cursor: Option<&str>) -> Result<T> {
        let mut url = self.base.join(endpoint)?;
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        if endpoint == "changes" {
            url.query_pairs_mut().append_pair("limit", "50");
        }
        let reply = self.client.get(url).header(AUTHORIZATION, self.auth.clone()).send()
            .map_err(|_| {
                if self.base.scheme() == "https" {
                    "verified HTTPS connection failed; check host, certificate and network. Local state retained"
                } else {
                    "loopback fixture request failed; local state retained"
                }
            })?;
        if endpoint == "changes" && reply.status() == StatusCode::GONE {
            return Err(SyncHalt::CursorExpired.into());
        }
        if !reply.status().is_success() {
            return Err(format!("server read got {}; local state retained", reply.status()).into());
        }
        decode(reply)
    }

    #[cfg(all(debug_assertions, not(target_os = "android")))]
    pub(super) fn hierarchy_reply(&self, cursor: Option<&str>, body: Option<&str>) -> Result<Response> {
        let mut url = self.base.join("fixture/hierarchy")?;
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        let request = match body {
            Some(frozen) => self.client.post(url).header(CONTENT_TYPE, "application/json").body(frozen.to_owned()),
            None => self.client.get(url),
        };
        request.header(AUTHORIZATION, self.auth.clone())
            .header("DayVector-Capabilities", "hierarchy-v1").send()
            .map_err(|_| "fixture outcome unknown; frozen command retained".into())
    }

    pub(super) fn subtask_reply(&self, cursor: Option<&str>, body: Option<&[u8]>, full: bool) -> Result<Response> {
        self.child_request(cursor,body,full,None)
    }

    pub(super) fn child_request(&self, cursor:Option<&str>, body:Option<&[u8]>, full:bool, updates:Option<uuid::Uuid>)->Result<Response>{
        if self.base.scheme() != "https" {
            return Err("subtasks require verified HTTPS".into());
        }
        let mut url = match updates {
            Some(g) => self.base.join(&format!("subtasks/updates/{g}"))?,
            None => self.base.join("subtasks")?,
        };
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        let request = match body {
            Some(bytes) => self.client.post(url).header(CONTENT_TYPE, "application/json").body(bytes.to_vec()),
            None => self.client.get(url),
        };
        request.header(AUTHORIZATION, self.auth.clone())
            .header("DayVector-Capabilities", if updates.is_some() { "subtask-create-read-v1,subtask-plan-v1,subtask-update-v1" } else if full { "subtask-create-read-v1,subtask-plan-v1" } else { super::subtasks::CAPABILITY })
            .send().map_err(|_| "subtask request outcome unknown; frozen command retained".into())
    }

    pub(super) fn verified_origin(&self) -> Result<String> {
        if self.base.scheme() != "https" {
            return Err("subtasks require verified HTTPS".into());
        }
        Ok(self.base.origin().ascii_serialization())
    }

    pub(super) fn submit(&self, frozen_body: &str) -> Result<Submission> {
        let reply = self
            .client
            .post(self.base.join("commands")?)
            .header(AUTHORIZATION, self.auth.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(frozen_body.to_owned())
            .send()
            .map_err(|_| "command outcome unknown; frozen command retained for retry")?;
        match reply.status() {
            StatusCode::OK => Ok(Submission::Accepted(decode::<Commit>(reply)?)),
            StatusCode::CONFLICT => Ok(Submission::Conflict(problem(reply)?)),
            StatusCode::BAD_REQUEST
            | StatusCode::NOT_FOUND
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNPROCESSABLE_ENTITY => Ok(Submission::Rejected(problem(reply)?)),
            status => Err(format!("server command got {status}; frozen command retained").into()),
        }
    }
}

fn https_base(origin: &str) -> Result<Url> {
    let invalid = || -> super::Failure {
        "HTTPS origin must have a host, optional nonzero port, and no path, user info, query or fragment".into()
    };
    let raw = origin.strip_prefix("https://").ok_or_else(invalid)?;
    if raw
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'\\')
        || raw
            .split_once('/')
            .is_some_and(|(_, extra)| !extra.is_empty())
    {
        return Err(invalid());
    }
    let mut base = Url::parse(origin).map_err(|_| invalid())?;
    if base.scheme() != "https"
        || base.host().is_none()
        || base.port() == Some(0)
        || !base.username().is_empty()
        || base.password().is_some()
        || origin.contains('@')
        || base.path() != "/"
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(invalid());
    }
    base.set_path("/v1/");
    Ok(base)
}

fn common_builder() -> ClientBuilder {
    Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(12))
        .no_proxy()
        .redirect(Policy::none())
}

fn bearer(token: &str) -> Result<HeaderValue> {
    let (id, secret) = token
        .strip_prefix("dv1.")
        .and_then(|part| part.split_once('.'))
        .ok_or("invalid token format")?;
    if id.len() != 36
        || uuid::Uuid::parse_str(id).is_err()
        || secret.len() != 64
        || !secret.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("invalid token format".into());
    }
    let temporary = Zeroizing::new(format!("Bearer {token}"));
    let mut auth = HeaderValue::from_str(&temporary).map_err(|_| "invalid token format")?;
    auth.set_sensitive(true);
    Ok(auth)
}

pub(super) fn read_token_file(file: &Path) -> Result<String> {
    let info = file.symlink_metadata()?;
    if !info.is_file() || info.file_type().is_symlink() || info.len() > 256 {
        return Err("token path must be a small regular file, not a link".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return Err("token file must have private permissions (0600)".into());
        }
    }
    let mut token = Zeroizing::new(String::new());
    std::fs::File::open(file)?
        .take(257)
        .read_to_string(&mut token)?;
    if token.len() > 256 {
        return Err("token file is too large".into());
    }
    Ok(std::mem::take(&mut *token))
}

pub(super) fn decode<T: DeserializeOwned>(response: Response) -> Result<T> {
    if response.content_length().is_some_and(|n| n > MAX_REPLY) {
        return Err("server reply too large".into());
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_REPLY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "could not read entire server reply; command retained")?;
    if bytes.len() as u64 > MAX_REPLY {
        return Err("server reply too large".into());
    }
    Ok(serde_json::from_slice(&bytes).map_err(|_| "server reply did not match the protocol")?)
}

pub(super) fn problem(response: Response) -> Result<Value> {
    let v: Value = decode(response)?;
    if v.get("code").and_then(Value::as_str).is_none() {
        return Err("server rejection has no structured error code; command retained".into());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_or_insecure_origins_fail_before_requesting_credentials() {
        for value in [
            "http://127.0.0.1:80",
            "https://user:pass@example.invalid",
            "https://@example.invalid",
            "https://example.invalid/other/",
            "https://example.invalid/%2e",
            "https://example.invalid/?origin=unsafe",
            "https://example.invalid/#fragment",
            "https://example.invalid:0",
        ] {
            assert!(
                SyncApi::https(value, HttpsTrust::WebPki, || panic!("credential requested"))
                    .is_err()
            );
        }
        assert_eq!(
            https_base("https://localhost:8443/").unwrap().as_str(),
            "https://localhost:8443/v1/"
        );
    }

    #[test]
    fn empty_or_invalid_ca_fails_before_requesting_credentials() {
        for bundle in [b"".as_slice(), b"not a PEM certificate".as_slice()] {
            assert!(SyncApi::https(
                "https://localhost",
                HttpsTrust::CustomCaOnly(bundle),
                || panic!("credential requested")
            )
            .is_err());
        }
    }
}
