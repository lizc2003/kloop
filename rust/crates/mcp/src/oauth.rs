//! MCP remote OAuth 2.1 — authorization code + PKCE(S256) + two-step discovery
//! (plan 34b). This is the wire protocol only: PKCE, RFC 9728/8414 discovery,
//! RFC 7591 dynamic client registration, the token exchange/refresh POSTs, a
//! loopback callback listener, and the request-time [`OAuthSession`] that
//! injects a bearer and refreshes it. Config, on-disk token storage, and
//! opening the browser live in the CLI (this crate never touches the terminal
//! or a config file) — the same split as the rest of kloop-mcp.
//!
//! Both reference implementations lean on a heavy OAuth crate (codex's `rmcp`
//! → `oauth2`; cc's SDK `auth.js`); kloop hand-writes the wire (a few GETs, two
//! form POSTs, a PKCE hash) and borrows only `sha2`/`getrandom`, matching the
//! "small crate, not a framework" line the SSE parser and HTML→text follow.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::header::ACCEPT;
use reqwest::header::AUTHORIZATION;
use reqwest::header::HeaderValue;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use url::Url;

use crate::error_body::ErrorBody;
use crate::error_body::read_error_body;
use crate::error_body::sanitize_display;

/// Refresh a token this many seconds before its absolute expiry so an in-flight
/// request doesn't race the deadline. cc uses 300s, codex 30s; the 401
/// fallback ([`OAuthSession::refresh_after_401`]) catches whatever still slips.
const REFRESH_SKEW_SECS: u64 = 60;

/// How long the loopback listener waits for the browser redirect before giving
/// up (both references use 5 minutes).
pub(crate) const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// One loopback connection gets a short lease: a browser pre-connect or a
/// local port scanner that never sends a request line must not consume the
/// whole login window.
const CALLBACK_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// Every OAuth HTTP request carries its own deadline. Without one, a token
/// endpoint that accepts the connection and never answers pins the refresh
/// lock (and the transport's session gate) forever.
const OAUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const OAUTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The loopback redirect path. RFC 8252 §7.3: for a loopback redirect only the
/// path must match a registration — the port is chosen fresh each login.
const REDIRECT_PATH: &str = "/callback";

/// A bearer credential from a token endpoint. Serialized into the CLI's on-disk
/// store; `expires_at` is ABSOLUTE (unix seconds) so a later process can judge
/// staleness — storing a relative `expires_in` can't survive a restart (both
/// references learned this and store absolute).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthToken {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// How this client identifies itself to the token endpoint. A secret comes from
/// dynamic registration, for a server that takes no public clients.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "method", content = "secret")]
pub enum ClientAuth {
    #[default]
    #[serde(rename = "none")]
    Public,
    #[serde(rename = "client_secret_post")]
    Post(String),
    #[serde(rename = "client_secret_basic")]
    Basic(String),
}

impl ClientAuth {
    pub fn is_public(&self) -> bool {
        matches!(self, Self::Public)
    }

    fn secret(&self) -> Option<&str> {
        match self {
            Self::Public => None,
            Self::Post(secret) | Self::Basic(secret) => Some(secret),
        }
    }

    /// The `Authorization` value (RFC 6749 §2.3.1: form-encoded, then base64).
    fn basic_header(&self, client_id: &str) -> Option<String> {
        let Self::Basic(secret) = self else {
            return None;
        };
        let pair = format!("{}:{}", form_encoded(client_id), form_encoded(secret));
        Some(format!("Basic {}", STANDARD.encode(pair)))
    }
}

fn form_encoded(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// The reply to a failed token request, for an error message. A server may
/// echo the request, so everything secret in it is removed as stored and as
/// sent.
fn token_error_detail(
    body: ErrorBody,
    client_id: &str,
    client_auth: &ClientAuth,
    secrets: &[&str],
) -> String {
    let secrets = secrets.iter().copied().chain(client_auth.secret());
    let mut hidden: Vec<String> = secrets
        .flat_map(|secret| [secret.to_string(), form_encoded(secret)])
        .collect();
    if let Some(header) = client_auth.basic_header(client_id) {
        hidden.extend(header.strip_prefix("Basic ").map(str::to_string));
    }
    let hidden: Vec<&str> = hidden.iter().map(String::as_str).collect();
    body.detail_suffix(&hidden)
}

/// A token-endpoint POST carrying `form` and the client's identity.
fn token_request(
    http: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    client_auth: &ClientAuth,
    form: &[(&str, &str)],
) -> reqwest::RequestBuilder {
    let mut form = form.to_vec();
    // Some servers answer form-encoded unless asked.
    let request = http.post(token_endpoint).header(ACCEPT, "application/json");
    // Never in the header and the body both.
    if let Some(header) = client_auth.basic_header(client_id) {
        let mut header = HeaderValue::from_str(&header).expect("Basic credentials are ASCII");
        header.set_sensitive(true);
        return request.header(AUTHORIZATION, header).form(&form);
    }
    form.push(("client_id", client_id));
    if let Some(secret) = client_auth.secret() {
        form.push(("client_secret", secret));
    }
    request.form(&form)
}

/// What a successful [`login`] yields — the token plus the facts the CLI must
/// persist to make request-time refresh self-contained (no re-discovery on
/// every start): the token endpoint, the resolved client_id, and the RFC 8707
/// `resource` (audience) that authorize/token/refresh all bind to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginOutcome {
    pub token: OAuthToken,
    pub client_id: String,
    pub client_auth: ClientAuth,
    pub token_endpoint: String,
    /// The audience: what the server's metadata calls itself, else its URL.
    pub resource: String,
    /// Stable identity for this login, preserved by every refresh. A re-login
    /// (even to the same account) mints a new one, so an in-flight request can
    /// tell a rotated token from a credential that may belong to another user.
    pub credential_id: String,
}

/// Endpoints resolved from RFC 8414 authorization-server metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AuthServerMetadata {
    /// Equal to the issuer the document was looked up for; the redirect must
    /// name the same one (RFC 9207).
    issuer: String,
    /// The server promises to name itself in every redirect.
    iss_in_redirect: bool,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    token_auth_methods: Option<Vec<String>>,
}

/// The token-endpoint JSON, shared by the code exchange and the refresh.
#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    scope: Option<String>,
}

impl TokenResponse {
    /// Fold into an [`OAuthToken`], turning `expires_in` into an absolute
    /// deadline and keeping `prev_refresh` when the server didn't rotate the
    /// refresh token (refresh responses often omit it).
    fn into_token(self, prev_refresh: Option<String>, now: u64) -> OAuthToken {
        OAuthToken {
            access_token: self.access_token,
            refresh_token: self.refresh_token.or(prev_refresh),
            expires_at: self.expires_in.map(|s| now.saturating_add(s)),
            scope: self.scope,
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// For requests that carry nothing secret.
fn oauth_http_client() -> reqwest::Client {
    build_oauth_client(reqwest::redirect::Policy::default())
}

/// For the token endpoint. A 307 or 308 would repeat the form, with its code,
/// refresh token and client secret, to wherever the reply points.
fn token_http_client() -> reqwest::Client {
    build_oauth_client(reqwest::redirect::Policy::none())
}

/// A connect budget and a whole-request budget, so no OAuth step can hang a
/// caller.
fn build_oauth_client(redirects: reqwest::redirect::Policy) -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(redirects)
        .connect_timeout(OAUTH_CONNECT_TIMEOUT)
        .timeout(OAUTH_HTTP_TIMEOUT)
        .build()
        // The builder fails only if the TLS backend cannot initialise, which
        // no OAuth request could survive anyway; this constructor is not
        // fallible for callers that hold a token already.
        .expect("building the OAuth HTTP client")
}

/// True when `token` expires within the proactive skew (so it should be
/// refreshed before use). A token with no `expires_at` never triggers this —
/// its only staleness signal is a 401.
fn near_expiry(token: &OAuthToken, now: u64) -> bool {
    token
        .expires_at
        .is_some_and(|exp| exp <= now.saturating_add(REFRESH_SKEW_SECS))
}

// ---------------------------------------------------------------------------
// PKCE + CSRF state
// ---------------------------------------------------------------------------

struct Pkce {
    verifier: String,
    challenge: String,
}

/// PKCE S256: a random 32-byte verifier (base64url), challenge =
/// base64url(sha256(verifier)). Only held for the single flow — never stored.
fn generate_pkce() -> Result<Pkce> {
    let verifier = random_token()?;
    let digest = Sha256::digest(verifier.as_bytes());
    Ok(Pkce {
        challenge: URL_SAFE_NO_PAD.encode(digest),
        verifier,
    })
}

/// A URL-safe random token from 32 CSPRNG bytes — the PKCE verifier and the
/// CSRF `state` are both this.
fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("OS RNG unavailable: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

// ---------------------------------------------------------------------------
// Discovery (RFC 9728 protected-resource → RFC 8414 authorization-server)
// ---------------------------------------------------------------------------

/// One challenge of a `WWW-Authenticate` field: what a login needs of it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Challenge {
    /// In lower case.
    scheme: String,
    metadata_url: Option<String>,
    scope: Option<String>,
}

/// Every challenge of a reply. Each may have a field of its own or share one
/// (RFC 9110 §11.6.1), so `Basic` can precede the `Bearer` that matters.
fn challenges(headers: &reqwest::header::HeaderMap) -> Vec<Challenge> {
    headers
        .get_all("www-authenticate")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(parse_challenges)
        .collect()
}

/// Split one field into its challenges. A word without `=` starts the next one.
fn parse_challenges(header: &str) -> Vec<Challenge> {
    let separates = |c: char| c.is_ascii_whitespace() || c == ',';
    let mut challenges = Vec::new();
    let mut rest = header;
    loop {
        rest = rest.trim_start_matches(separates);
        if rest.is_empty() {
            return challenges;
        }
        let end = rest
            .find(|c| separates(c) || c == '=')
            .unwrap_or(rest.len());
        let name = rest[..end].to_ascii_lowercase();
        let after = rest[end..].trim_start();
        let Some(value) = after.strip_prefix('=') else {
            challenges.push(Challenge {
                scheme: name,
                ..Challenge::default()
            });
            rest = after;
            continue;
        };
        let value = value.trim_start();
        let mut text = String::new();
        rest = if let Some(quoted) = value.strip_prefix('"') {
            let mut chars = quoted.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => text.extend(chars.next()),
                    c => text.push(c),
                }
            }
            chars.as_str()
        } else {
            let end = value.find(separates).unwrap_or(value.len());
            text.push_str(&value[..end]);
            &value[end..]
        };
        if let Some(challenge) = challenges.last_mut()
            && !text.is_empty()
        {
            match name.as_str() {
                "resource_metadata" => challenge.metadata_url = Some(text),
                "scope" => challenge.scope = Some(text),
                _ => {}
            }
        }
    }
}

fn well_known_metadata_urls(server: &Url) -> Vec<String> {
    let root = format!(
        "{}/.well-known/oauth-protected-resource",
        server.origin().ascii_serialization()
    );
    // RFC 9728 §3.1: inserted before the path and query, which may be what
    // tells tenants apart.
    let mut own = format!("{root}{}", server.path().trim_end_matches('/'));
    if let Some(query) = server.query() {
        own = format!("{own}?{query}");
    }
    vec![own, root]
}

/// A URL from a server, for an error message: a query may be a signature and
/// user info a password, so neither is shown.
fn shown_url(url: &str) -> String {
    let Ok(url) = Url::parse(url) else {
        return "an invalid URL".to_string();
    };
    let query = if url.query().is_some() { "?…" } else { "" };
    let shown = format!(
        "{}{}{query}",
        url.origin().ascii_serialization(),
        url.path()
    );
    kloop_protocol::clip_chars(&shown, 300, "…").into_owned()
}

/// The parts of a protected-resource metadata document a login uses.
#[derive(Debug)]
struct ResourceMetadata {
    resource: String,
    /// At least one, in the document's order.
    issuers: Vec<String>,
    scopes: Vec<String>,
}

/// Whether a metadata document speaks for this endpoint: it must name the
/// endpoint or the endpoint's whole origin. RFC 9728 §3.3 allows only the one
/// that matches where the document was found, but public servers serve the
/// endpoint's document at the origin's URL, and the official SDK takes the
/// origin's name anywhere. Any other name means the document would pick the
/// authorization server of somebody else's resource.
fn covers_endpoint(resource: &str, server: &Url) -> bool {
    fn parts(url: &Url) -> (url::Origin, &str, Option<&str>) {
        (url.origin(), url.path().trim_end_matches('/'), url.query())
    }
    Url::parse(resource).is_ok_and(|resource| {
        let named = parts(&resource);
        named == parts(server) || named == (server.origin(), "", None)
    })
}

/// Step 2: GET the PRM document and check that it is about this endpoint.
async fn fetch_prm(
    http: &reqwest::Client,
    prm_url: &str,
    server: &Url,
) -> Result<ResourceMetadata> {
    let doc: Value = http
        .get(prm_url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        // The caller names the address, without its query.
        .map_err(reqwest::Error::without_url)?
        .json()
        .await
        .context("protected-resource metadata is not JSON")?;
    let resource = doc["resource"]
        .as_str()
        .context("protected-resource metadata has no resource")?;
    if !covers_endpoint(resource, server) {
        bail!(
            "metadata is for {}, not for this server",
            shown_url(resource)
        );
    }
    let issuers = string_array(&doc["authorization_servers"]).unwrap_or_default();
    if issuers.is_empty() {
        bail!("protected-resource metadata has no authorization_servers");
    }
    Ok(ResourceMetadata {
        resource: resource.to_string(),
        issuers,
        scopes: string_array(&doc["scopes_supported"]).unwrap_or_default(),
    })
}

/// Step 3: fetch the authorization-server metadata for `issuer`. Tries the
/// path-aware RFC 8414 variants first (path-scoped issuers are common), falling
/// back to OIDC discovery, until one returns usable endpoints. A document that
/// names another issuer is never used (RFC 8414 §3.3): it would let whoever
/// serves it borrow that issuer's identity. A variant that ignores the path
/// answers for the root issuer, so the remaining variants are still tried.
///
/// `issuers` are the accepted spellings of one issuer; the first is looked up,
/// and the one the document uses becomes the issuer of this login.
async fn fetch_as_metadata(http: &reqwest::Client, issuers: &[&str]) -> Result<AuthServerMetadata> {
    let issuer = issuers[0];
    let mut last_err = None;
    let mut rejected = None;
    for candidate in as_metadata_candidates(issuer)? {
        let response = http
            .get(&candidate)
            .header(ACCEPT, "application/json")
            .send()
            .await;
        match response {
            Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
                Ok(doc) => {
                    let Some(issuer) = issuers.iter().find(|issuer| doc["issuer"] == **issuer)
                    else {
                        let expected = shown_url(issuer);
                        let named = match doc["issuer"].as_str().map(shown_url) {
                            // What tells them apart was normalized or hidden.
                            Some(named) if named == expected => {
                                format!("issuer {named} in another spelling")
                            }
                            Some(named) => format!("issuer {named}"),
                            None => "no issuer".to_string(),
                        };
                        rejected.get_or_insert_with(|| {
                            anyhow!(
                                "{candidate}: metadata names {named}, expected exactly {expected}"
                            )
                        });
                        continue;
                    };
                    let meta = match parse_as_metadata(&doc, issuer) {
                        Ok(meta) => meta,
                        Err(e) => {
                            rejected.get_or_insert_with(|| anyhow!("{candidate}: {e}"));
                            continue;
                        }
                    };
                    match validate_as_metadata(&meta) {
                        Ok(()) => return Ok(meta),
                        // A well-formed document naming a non-web endpoint is
                        // a definitive answer: do not fall back to another
                        // discovery variant and hide it.
                        Err(e) => return Err(anyhow!("{candidate}: {e}")),
                    }
                }
                Err(e) => last_err = Some(anyhow!("{candidate}: invalid JSON: {e}")),
            },
            Ok(resp) => last_err = Some(anyhow!("{candidate}: {}", resp.status())),
            Err(e) => last_err = Some(anyhow!("{candidate}: {}", e.without_url())),
        }
    }
    // The likelier cause than a later variant's 404.
    Err(rejected
        .or(last_err)
        .unwrap_or_else(|| anyhow!("no authorization-server metadata for {}", shown_url(issuer))))
}

fn parse_as_metadata(doc: &Value, issuer: &str) -> Result<AuthServerMetadata> {
    let endpoint = |name: &str| {
        doc[name]
            .as_str()
            .map(str::to_string)
            .with_context(|| format!("metadata has no {name}"))
    };
    let authorization_endpoint = endpoint("authorization_endpoint")?;
    let token_endpoint = endpoint("token_endpoint")?;
    // A server that ignores the challenge would hand the tokens to whoever
    // intercepts the code, and only the metadata can tell (MCP authorization,
    // "Authorization Code Protection").
    if !string_array(&doc["code_challenge_methods_supported"])
        .is_some_and(|methods| methods.iter().any(|method| method == "S256"))
    {
        bail!("the authorization server does not announce PKCE with S256, which MCP requires");
    }
    Ok(AuthServerMetadata {
        issuer: issuer.to_string(),
        iss_in_redirect: doc["authorization_response_iss_parameter_supported"] == true,
        authorization_endpoint,
        token_endpoint,
        registration_endpoint: doc["registration_endpoint"].as_str().map(str::to_string),
        token_auth_methods: string_array(&doc["token_endpoint_auth_methods_supported"]),
    })
}

/// Endpoints reach the OS's URL opener or reqwest, so only `http`/`https` may
/// pass: a server that advertises `file:`, `smb:` or a registered app scheme
/// could otherwise make `kloop mcp login` launch a local handler or mount a
/// share. Plain `http` is allowed (local authorization servers and tests).
/// Errors name the field and the scheme, never the full URL (it may carry a
/// query).
fn validate_as_metadata(meta: &AuthServerMetadata) -> Result<()> {
    validate_endpoint("authorization_endpoint", &meta.authorization_endpoint)?;
    validate_endpoint("token_endpoint", &meta.token_endpoint)?;
    if let Some(endpoint) = &meta.registration_endpoint {
        validate_endpoint("registration_endpoint", endpoint)?;
    }
    Ok(())
}

fn validate_endpoint(field: &str, value: &str) -> Result<()> {
    // `url::ParseError`'s Display names the reason without echoing the input.
    let url = Url::parse(value).map_err(|e| anyhow!("invalid {field}: {e}"))?;
    match url.scheme() {
        "http" | "https" => Ok(()),
        scheme => bail!(
            "{field} has unsupported scheme '{scheme}'; OAuth endpoints must be http or https"
        ),
    }
}

/// The RFC 8414 / OIDC well-known URLs to probe for `issuer`, in the order MCP
/// prescribes. For a path-scoped issuer (`https://h/tenant`) the last one, the
/// nested form of the OAuth name, is in no specification; it is a leftover that
/// can only add an answer.
fn as_metadata_candidates(issuer: &str) -> Result<Vec<String>> {
    let url = Url::parse(issuer).map_err(|e| anyhow!("invalid issuer URL: {e}"))?;
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let well_known = ["oauth-authorization-server", "openid-configuration"];
    let mut out = Vec::new();
    if path.is_empty() {
        for wk in well_known {
            out.push(format!("{origin}/.well-known/{wk}"));
        }
    } else {
        for wk in well_known {
            out.push(format!("{origin}/.well-known/{wk}{path}"));
        }
        for wk in well_known.iter().rev() {
            out.push(format!("{origin}{path}/.well-known/{wk}"));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Dynamic client registration (RFC 7591)
// ---------------------------------------------------------------------------

/// Register this client and return its `client_id` and how it authenticates.
/// `native` is what permits a loopback redirect: a server may assume `web` when
/// it is left out and refuse the redirect URI. Used only when no client_id was
/// preconfigured. A public client is asked for unless the server takes none.
async fn register_client(
    http: &reqwest::Client,
    registration_endpoint: &str,
    redirect_uri: &str,
    auth_methods: Option<&[String]>,
) -> Result<(String, ClientAuth)> {
    let auth_method = match auth_methods {
        // RFC 8414 §2: what leaving the list out means.
        None => "client_secret_basic",
        Some(supported) => ["none", "client_secret_post", "client_secret_basic"]
            .into_iter()
            .find(|method| supported.iter().any(|m| m == method))
            .unwrap_or("none"),
    };
    let body = json!({
        "client_name": "kloop",
        "application_type": "native",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    let resp = http.post(registration_endpoint).json(&body).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let detail = read_error_body(resp).await?.detail_suffix(&[]);
        bail!("client registration failed: {status}{detail}");
    }
    let doc: Value = resp
        .json()
        .await
        .context("client registration response is not JSON")?;
    let client_id = doc["client_id"]
        .as_str()
        .context("client registration response has no client_id")?;
    // The server may have settled on another method than the one asked for. If
    // it says nothing and gives no secret, there is none to send.
    let auth_method = match (&doc["token_endpoint_auth_method"], &doc["client_secret"]) {
        (Value::String(settled), _) => settled,
        (_, Value::String(_)) => auth_method,
        _ => "none",
    };
    let secret = || {
        doc["client_secret"]
            .as_str()
            .map(str::to_string)
            .context("client registration requires a secret but returned none")
    };
    let client_auth = match auth_method {
        "none" => ClientAuth::Public,
        "client_secret_post" => ClientAuth::Post(secret()?),
        "client_secret_basic" => ClientAuth::Basic(secret()?),
        other => bail!("client registration chose an unsupported authentication method {other:?}"),
    };
    Ok((client_id.to_string(), client_auth))
}

// ---------------------------------------------------------------------------
// Authorize URL + loopback callback
// ---------------------------------------------------------------------------

/// Build the authorization-request URL: response_type=code, PKCE S256, the CSRF
/// `state`, and (RFC 8707) `resource` binding the grant to the MCP server.
fn build_authorize_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
    scope: Option<&str>,
    resource: &str,
) -> Result<String> {
    let mut url = Url::parse(authorization_endpoint)
        .with_context(|| format!("invalid authorization_endpoint '{authorization_endpoint}'"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", client_id);
        q.append_pair("redirect_uri", redirect_uri);
        q.append_pair("code_challenge", challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("state", state);
        if let Some(scope) = scope.filter(|s| !s.is_empty()) {
            q.append_pair("scope", scope);
        }
        q.append_pair("resource", resource);
    }
    Ok(url.into())
}

/// What the redirect of this login must carry.
#[derive(Clone, Copy)]
struct ExpectedRedirect<'a> {
    state: &'a str,
    issuer: &'a str,
    iss_required: bool,
}

impl ExpectedRedirect<'_> {
    /// RFC 9207: compared as plain strings, and required only from a server
    /// that announced it.
    fn issuer_matches(&self, iss: Option<&String>) -> bool {
        match iss {
            Some(iss) => iss == self.issuer,
            None => !self.iss_required,
        }
    }
}

/// Wait for the browser to hit the loopback redirect, returning the `code` once
/// the `state` matches. Ignores any other request (favicon, root, a wrong
/// state, an idle pre-connect) and keeps waiting: aborting on one stray local
/// request would let anything on the machine cancel the login. Bounded by
/// `timeout` overall and `connection_timeout` per connection.
async fn await_callback(
    listener: TcpListener,
    expected: ExpectedRedirect<'_>,
    timeout: Duration,
    connection_timeout: Duration,
) -> Result<String> {
    let accept = async {
        let listener_ref = &listener;
        loop {
            // A peer that resets while the kernel is completing the accept, or
            // a signal-interrupted accept, says nothing about the login.
            let mut stream = next_callback_connection(|| async move {
                listener_ref.accept().await.map(|(stream, _)| stream)
            })
            .await?;
            let outcome = tokio::time::timeout(
                connection_timeout,
                handle_callback_connection(&mut stream, expected),
            )
            .await;
            match outcome {
                Ok(Ok(Some(code))) => return Ok(code),
                Ok(Ok(None)) | Err(_) => continue,
                Ok(Err(error)) => return Err(error),
            }
        }
    };
    match tokio::time::timeout(timeout, accept).await {
        Ok(result) => result,
        Err(_) => bail!("timed out after {timeout:?} waiting for the OAuth callback"),
    }
}

/// Accept until a connection arrives, retrying the peer-level errors above.
async fn next_callback_connection<F, Fut, S>(mut accept: F) -> Result<S>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::io::Result<S>>,
{
    loop {
        match accept().await {
            Ok(stream) => return Ok(stream),
            Err(error) if transient_accept_error(&error) => continue,
            Err(error) => return Err(error).context("OAuth callback accept failed"),
        }
    }
}

/// Accept errors that describe one failed peer, not the listener itself.
fn transient_accept_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::Interrupted
    )
}

/// One loopback connection. `Ok(Some(code))` is the authorization code,
/// `Ok(None)` a request to ignore (including a read error on this connection),
/// and `Err` a redirect of this flow (the state matches) that ends the login:
/// the authorization server's own `error=`, or one from another issuer.
async fn handle_callback_connection<S>(
    stream: &mut S,
    expected: ExpectedRedirect<'_>,
) -> Result<Option<String>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let line = match read_request_line(stream).await {
        Ok(line) => line,
        // A reset, half-open socket, or garbage client is not the browser.
        Err(_) => return Ok(None),
    };
    let target = line.split_whitespace().nth(1).unwrap_or("");
    let (params, repeated) = parse_query(target);
    let state_matches = params
        .get("state")
        .is_some_and(|state| state == expected.state);
    // Before anything in the response is used or shown: a code from another
    // server must not reach the token endpoint, nor its error the user.
    let answers = params.contains_key("code") || params.contains_key("error");
    if state_matches && answers && repeated {
        write_response(stream, "Authorization failed", "You can close this window.").await;
        bail!("the redirect repeats a parameter; nothing was sent to the token endpoint");
    }
    if state_matches && answers && !expected.issuer_matches(params.get("iss")) {
        write_response(stream, "Authorization failed", "You can close this window.").await;
        bail!(
            "the redirect does not name the authorization server this login started with ({}); \
             nothing was sent to the token endpoint",
            shown_url(expected.issuer)
        );
    }
    if let Some(error) = params.get("error") {
        if !state_matches {
            // A forged error redirect (or one for another flow) must not end
            // this login.
            write_response(stream, "Waiting…", "Waiting for the OAuth redirect.").await;
            return Ok(None);
        }
        let desc = params.get("error_description");
        write_response(stream, "Authorization failed", "You can close this window.").await;
        let detail = desc.map(|d| format!(": {d}")).unwrap_or_default();
        bail!(
            "authorization server returned error {}",
            sanitize_display(&format!("'{error}'{detail}"))
        );
    }
    let (Some(code), true) = (params.get("code"), state_matches) else {
        // No code, or a code this flow did not ask for: ignore it.
        write_response(stream, "Waiting…", "Waiting for the OAuth redirect.").await;
        return Ok(None);
    };
    write_response(
        stream,
        "Login complete",
        "kloop is now authorized. You can close this window.",
    )
    .await;
    Ok(Some(code.clone()))
}

/// Read the HTTP request line (up to the first newline) — all we need is the
/// `GET <target> HTTP/1.1`. Bounded so a misbehaving client can't stream
/// forever.
async fn read_request_line<S>(stream: &mut S) -> Result<String>
where
    S: AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read(&mut byte).await? == 1 {
        match byte[0] {
            b'\n' => break,
            b'\r' => {}
            b => buf.push(b),
        }
        if buf.len() > 8192 {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Parse a request target's query string into a map, percent-decoding values.
/// Also reports whether a name occurs twice, which RFC 6749 §3.1 forbids: with
/// two values for `iss`, which one was checked would be an accident.
fn parse_query(target: &str) -> (HashMap<String, String>, bool) {
    let mut params = HashMap::new();
    let mut repeated = false;
    if let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) {
        for (name, value) in url.query_pairs().into_owned() {
            repeated |= params.insert(name, value).is_some();
        }
    }
    (params, repeated)
}

async fn write_response<S>(stream: &mut S, title: &str, message: &str)
where
    S: AsyncWrite + Unpin,
{
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:4rem auto\">\
         <h2>{title}</h2><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
}

// ---------------------------------------------------------------------------
// Token exchange
// ---------------------------------------------------------------------------

/// The client-identity fields the authorization-code exchange sends alongside
/// the per-flow `code`/`verifier` (grouped so the exchange stays a few args).
struct ExchangeParams<'a> {
    token_endpoint: &'a str,
    redirect_uri: &'a str,
    client_id: &'a str,
    client_auth: &'a ClientAuth,
    resource: &'a str,
}

/// Exchange the authorization `code` for tokens (PKCE `code_verifier`, RFC 8707
/// `resource`).
async fn exchange_code(
    params: &ExchangeParams<'_>,
    code: &str,
    verifier: &str,
    now: u64,
) -> Result<OAuthToken> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", params.redirect_uri),
        ("code_verifier", verifier),
        ("resource", params.resource),
    ];
    let resp = token_request(
        &token_http_client(),
        params.token_endpoint,
        params.client_id,
        params.client_auth,
        &form,
    )
    .send()
    .await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = read_error_body(resp).await?;
        let detail = token_error_detail(
            body,
            params.client_id,
            params.client_auth,
            &[code, verifier],
        );
        bail!("token exchange failed: {status}{detail}");
    }
    let parsed: TokenResponse = resp.json().await.context("token response is not JSON")?;
    Ok(parsed.into_token(None, now))
}

// ---------------------------------------------------------------------------
// Interactive login flow
// ---------------------------------------------------------------------------

/// Run the full interactive login and return the credential to persist.
/// `open_url` is the caller's hook to present the authorization URL (the CLI
/// prints it and best-effort opens a browser) — this crate never touches the
/// terminal, and reqwest stays inside this crate (not the CLI). Discovery →
/// client_id (preconfigured or DCR) → loopback callback → code exchange.
/// `configured_scopes` overrides the scope found by discovery when non-empty.
pub async fn login(
    server_url: &str,
    preconfigured_client_id: Option<&str>,
    configured_scopes: &[String],
    open_url: impl FnOnce(&str) -> Result<()>,
) -> Result<LoginOutcome> {
    let http = &oauth_http_client();
    let Discovery {
        meta,
        scope,
        resource,
    } = discover(http, server_url).await?;

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("cannot bind the loopback OAuth callback listener")?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}{REDIRECT_PATH}");

    let (client_id, client_auth) = match preconfigured_client_id {
        Some(id) => (id.to_string(), ClientAuth::Public),
        None => {
            let registration_endpoint = meta.registration_endpoint.as_deref().context(
                "server offers no registration_endpoint and no client_id was configured; \
                 set oauth_client_id in [mcp.servers.<name>]",
            )?;
            let auth_methods = meta.token_auth_methods.as_deref();
            register_client(http, registration_endpoint, &redirect_uri, auth_methods).await?
        }
    };

    let pkce = generate_pkce()?;
    let state = random_token()?;
    let scope = joined_scopes(configured_scopes).or(scope);
    let authorize_url = build_authorize_url(
        &meta.authorization_endpoint,
        &client_id,
        &redirect_uri,
        &pkce.challenge,
        &state,
        scope.as_deref(),
        &resource,
    )?;

    open_url(&authorize_url)?;
    let code = await_callback(
        listener,
        ExpectedRedirect {
            state: &state,
            issuer: &meta.issuer,
            iss_required: meta.iss_in_redirect,
        },
        CALLBACK_TIMEOUT,
        CALLBACK_CONNECTION_TIMEOUT,
    )
    .await?;

    let token = exchange_code(
        &ExchangeParams {
            token_endpoint: &meta.token_endpoint,
            redirect_uri: &redirect_uri,
            client_id: &client_id,
            client_auth: &client_auth,
            resource: &resource,
        },
        &code,
        &pkce.verifier,
        now_unix(),
    )
    .await?;

    Ok(LoginOutcome {
        token,
        client_id,
        client_auth,
        token_endpoint: meta.token_endpoint,
        resource,
        credential_id: random_token()?,
    })
}

/// What a login needs to know before it can open the browser.
#[derive(Debug)]
struct Discovery {
    meta: AuthServerMetadata,
    /// `None` leaves the scope to the authorization server.
    scope: Option<String>,
    /// The identifier tokens are asked for (RFC 8707).
    resource: String,
}

/// Two-step discovery: a protected-resource metadata document (PRM), then the
/// metadata of an authorization server it names. The addresses challenges name
/// come first (RFC 9728), then the well-known ones, this endpoint's before the
/// origin's. Only a document whose authorization server is usable too ends the
/// search. The scope is the one asked for by the challenge that led to the
/// document, else the document's; the authorization server's list is not used,
/// as it covers everything that server protects.
///
/// If no document names an authorization server, the server's own origin is
/// tried as the issuer (some servers are their own).
async fn discover(http: &reqwest::Client, server_url: &str) -> Result<Discovery> {
    let server = Url::parse(server_url).with_context(|| format!("invalid url '{server_url}'"))?;
    // A real MCP request comes first: many servers answer GET with a bare 405.
    // It needs no session, and listing tools is likelier to be protected than
    // `server/discover`, which a server may leave public.
    let method = "tools/list";
    let params = crate::modern::with_meta(json!({}));
    let post = http
        .post(server.clone())
        .header(ACCEPT, "application/json, text/event-stream")
        .headers(crate::http::modern_headers(method, &params, &[])?)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
    let get = http.get(server.clone()).header(ACCEPT, "application/json");

    // For a document no challenge led to.
    let mut general_scope = None;
    let mut tried = Vec::new();
    let mut tried_issuers = Vec::new();
    let mut unusable = Vec::new();
    for request in [Some(post), Some(get), None] {
        let candidates: Vec<(String, Option<String>)> = match request {
            Some(request) => {
                let challenges = match request.send().await {
                    Ok(resp) => challenges(resp.headers()),
                    Err(_) => Vec::new(),
                };
                general_scope = general_scope.or_else(|| {
                    let mut bearer = challenges.iter().filter(|c| c.scheme == "bearer");
                    bearer.find_map(|c| c.scope.clone())
                });
                challenges
                    .into_iter()
                    .filter_map(|c| Some((c.metadata_url?, c.scope)))
                    .collect()
            }
            None => well_known_metadata_urls(&server)
                .into_iter()
                .map(|url| (url, general_scope.clone()))
                .collect(),
        };
        for (candidate, scope) in candidates {
            if tried.contains(&candidate) {
                continue;
            }
            let found = fetch_prm(http, &candidate, &server).await;
            let shown = shown_url(&candidate);
            tried.push(candidate);
            let found = match found {
                Ok(found) => found,
                Err(error) => {
                    unusable.push(format!("{shown}: {error}"));
                    continue;
                }
            };
            for issuer in &found.issuers {
                if tried_issuers.contains(issuer) {
                    continue;
                }
                match fetch_as_metadata(http, &[issuer]).await {
                    Ok(meta) => {
                        return Ok(Discovery {
                            meta,
                            scope: scope.or_else(|| joined_scopes(&found.scopes)),
                            resource: found.resource,
                        });
                    }
                    Err(error) => unusable.push(format!("{shown}: {error}")),
                }
                tried_issuers.push(issuer.clone());
            }
        }
    }
    let unusable = unusable.join("; ");
    if !tried_issuers.is_empty() {
        // The server said who authorizes it; a guess must not overrule that.
        bail!("no usable authorization server: {unusable}");
    }
    // Nobody stated this issuer; it is our guess from the URL, and a root
    // issuer is commonly spelled either way. Both have the same metadata URL.
    let origin = server.origin().ascii_serialization();
    let meta = fetch_as_metadata(http, &[&origin, &format!("{origin}/")])
        .await
        .map_err(|error| anyhow!("{error} (no usable protected-resource metadata: {unusable})"))?;
    Ok(Discovery {
        meta,
        scope: general_scope,
        resource: server_url.to_string(),
    })
}

fn joined_scopes(scopes: &[String]) -> Option<String> {
    (!scopes.is_empty()).then(|| scopes.join(" "))
}

fn string_array(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|items| {
        items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    })
}

// ---------------------------------------------------------------------------
// Request-time session: bearer injection + refresh
// ---------------------------------------------------------------------------

/// The refreshable half of a stored OAuth credential: the token plus what is
/// needed to renew it. A fresh `kloop mcp login` can change any of it (dynamic
/// registration, a server that moved or renamed itself), so adoption and
/// compare-and-swap move all of it together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthCredential {
    pub token_endpoint: String,
    pub client_id: String,
    pub client_auth: ClientAuth,
    /// The audience every refresh asks for (RFC 8707).
    pub resource: String,
    pub token: OAuthToken,
    /// Minted once per login and carried through every refresh; adoption of a
    /// credential with a different id means the account may have changed.
    pub credential_id: String,
}

/// How a refresh call updated the session's bearer. Callers on the 401 retry
/// path distinguish adopting a stored credential from hitting the token
/// endpoint: if an adopted token (e.g. one with no `expires_in`, or revoked
/// early) also 401s, the caller may still try one real refresh with its
/// `refresh_token` before demanding a new login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// A fresh credential came back from the token endpoint.
    Refreshed,
    /// Adopted another credential from the shared store without contacting the
    /// token endpoint.
    Adopted,
}

/// The CLI's credential store, as a request-time session sees it. kloop-mcp
/// never touches disk or a config file; the CLI implements this over its
/// private token file and keeps the lock/serialization rules there.
pub trait TokenStore: Send + Sync {
    /// Serialize refreshes of this one credential across processes. The call
    /// blocks while another process holds the lock, so run it on a blocking
    /// task. The returned guard is held through the token-endpoint request.
    fn lock_for_refresh(&self) -> Result<Box<dyn RefreshLock>>;
}

/// Exclusive per-credential refresh lock plus the credential reads/writes that
/// must see the latest stored value. The store's own file lock is taken only
/// for each operation here, so a concurrent login is not blocked by a refresh
/// request and can win: [`RefreshLock::store`] reports that replacement back.
pub trait RefreshLock: Send + Sync {
    /// The credential currently stored, or `None` if it was removed (logout).
    /// A removed entry must never be recreated by a refresh.
    fn load(&self) -> Result<Option<OAuthCredential>>;

    /// Replace `expected` with `new` when the store still holds `expected`.
    fn store(&self, expected: &OAuthCredential, new: &OAuthCredential) -> Result<StoreResult>;
}

/// What a conditional write found in the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreResult {
    /// The refreshed credential is now stored.
    Stored,
    /// Another refresh or a fresh login already replaced the credential. The
    /// caller must adopt this credential instead of writing its own result.
    Replaced(Box<OAuthCredential>),
    /// The credential was removed (logout); it stays removed.
    Removed,
}

enum RefreshReason {
    /// Proactive refresh from `bearer()` because the current token was near
    /// expiry. Adopting a stored credential with the same `access_token` is
    /// still usable as long as its `expires_at` is no longer near expiry.
    NearExpiry { stale_access: String },
    /// Reactive refresh after the resource server returned 401 for
    /// `rejected_bearer`. An adopted credential carrying the exact same bearer
    /// cannot satisfy the server and must be refreshed further.
    Rejected401 { rejected_bearer: String },
}

struct SessionState {
    /// Active credential used for bearer injection and refresh requests.
    current: OAuthCredential,
    /// Last credential confirmed to match the on-disk store. When a write
    /// fails, `current` advances to the rotated token while `persisted` stays
    /// at the old value, so the next refresh does not mistake the stale file
    /// for a newer peer credential and discard our live refresh token.
    persisted: OAuthCredential,
    /// Whether `current` came from a token-endpoint refresh or from adopting
    /// the shared store, so concurrent 401 waiters receive the same verdict.
    current_origin: RefreshOutcome,
}

/// Holds a server's live OAuth credential and refreshes it. Shared (one per
/// server, across every thread) behind the [`HttpTransport`](crate).
/// `refresh_lock` serializes refreshes inside one session (a herd of concurrent
/// 401s refreshes once); `store` carries the cross-process lock and persistence.
pub struct OAuthSession {
    http: reqwest::Client,
    state: Mutex<SessionState>,
    refresh_lock: tokio::sync::Mutex<()>,
    store: Option<Arc<dyn TokenStore>>,
    warn: Box<dyn Fn(&str) + Send + Sync>,
    needs_relogin: AtomicBool,
    /// 关停与任务登记在 `refreshes` 锁内互斥。已登记的任务在准备发请求时检查此标记。
    shutting_down: AtomicBool,
    /// Refreshes run on their own task so cancelling a caller cannot lose a
    /// rotated token; these handles are what shutdown waits on.
    refreshes: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl OAuthSession {
    /// `store` is where a refreshed credential is persisted; `warn` receives
    /// non-fatal problems (a failed write whose in-memory token is still used).
    pub fn new(
        credential: OAuthCredential,
        store: Option<Arc<dyn TokenStore>>,
        warn: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        Self::with_client(token_http_client(), credential, store, warn)
    }

    fn with_client(
        http: reqwest::Client,
        credential: OAuthCredential,
        store: Option<Arc<dyn TokenStore>>,
        warn: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Self {
        OAuthSession {
            http,
            state: Mutex::new(SessionState {
                current: credential.clone(),
                persisted: credential,
                current_origin: RefreshOutcome::Adopted,
            }),
            refresh_lock: tokio::sync::Mutex::new(()),
            store,
            warn,
            needs_relogin: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            refreshes: Mutex::new(Vec::new()),
        }
    }

    /// The current token for `credential_id`, or `None` when the session has
    /// moved to a credential with a different identity (a re-login that may be
    /// another account). Read under one lock with the token, and never
    /// refreshes.
    pub(crate) fn current_access_token_for(&self, credential_id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        (state.current.credential_id == credential_id)
            .then(|| state.current.token.access_token.clone())
    }

    /// The access token to send now, refreshing first if it's within the skew
    /// of expiring.
    pub async fn bearer(self: &Arc<Self>) -> Result<String> {
        Ok(self.request_bearer().await?.0)
    }

    /// The bearer plus the credential identity it belongs to, read together
    /// after any refresh so an in-flight request can later prove a rotated
    /// token is still the same login.
    pub(crate) async fn request_bearer(self: &Arc<Self>) -> Result<(String, String)> {
        let (access, expired) = {
            let state = self.state.lock().unwrap();
            (
                state.current.token.access_token.clone(),
                near_expiry(&state.current.token, now_unix()),
            )
        };
        if expired {
            self.refresh_if_current(RefreshReason::NearExpiry {
                stale_access: access,
            })
            .await?;
        }
        let state = self.state.lock().unwrap();
        Ok((
            state.current.token.access_token.clone(),
            state.current.credential_id.clone(),
        ))
    }

    /// A request that carried `used_bearer` got a 401: refresh once (unless a
    /// concurrent caller already moved past that token) so the caller can
    /// replay with the fresh one.
    pub async fn refresh_after_401(self: &Arc<Self>, used_bearer: &str) -> Result<RefreshOutcome> {
        self.refresh_if_current(RefreshReason::Rejected401 {
            rejected_bearer: used_bearer.to_string(),
        })
        .await
    }

    pub fn needs_relogin(&self) -> bool {
        self.needs_relogin.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_relogin_required(&self) {
        self.needs_relogin.store(true, Ordering::Relaxed);
    }

    /// Stop queued refreshes from starting new token-endpoint POSTs without
    /// waiting. Multi-session shutdown calls this on every session before
    /// entering its shared wait loop so an earlier slow refresh cannot leave
    /// later sessions un-gated when the shutdown budget runs out.
    pub fn begin_shutdown(&self) {
        let _refreshes = self.refreshes.lock().unwrap();
        self.shutting_down.store(true, Ordering::Release);
    }

    /// Wait for refreshes already started. Shutdown uses this so a rotated
    /// token is not dropped when the process exits right after a refresh began.
    /// Queued tasks that have not yet sent their token-endpoint POST are
    /// stopped from starting a new rotation with no time left to persist it.
    pub async fn wait_for_refreshes(&self, timeout: Duration) {
        self.begin_shutdown();
        let tasks = std::mem::take(&mut *self.refreshes.lock().unwrap());
        if tasks.is_empty() {
            return;
        }
        let wait = async {
            for task in tasks {
                let _ = task.await;
            }
        };
        let _ = tokio::time::timeout(timeout, wait).await;
    }

    /// Refresh only if the live token still satisfies `reason` — the dedup
    /// that turns a herd of concurrent 401s (all holding the same token) into a
    /// single refresh. The refresh runs on its own task: a caller cancelled
    /// while waiting for it (Esc, a request deadline) must not cancel the
    /// request or the write that follows a rotated refresh token.
    async fn refresh_if_current(self: &Arc<Self>, reason: RefreshReason) -> Result<RefreshOutcome> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        {
            let mut refreshes = self.refreshes.lock().unwrap();
            if self.shutting_down.load(Ordering::Acquire) {
                bail!("OAuth session is shutting down; skipped token refresh");
            }
            refreshes.retain(|task| !task.is_finished());
            let session = Arc::clone(self);
            refreshes.push(tokio::spawn(async move {
                let result = session.refresh_once(reason).await;
                let _ = sender.send(result);
            }));
        }
        receiver
            .await
            .map_err(|_| anyhow!("token refresh task ended without a result"))?
    }

    async fn refresh_once(self: &Arc<Self>, reason: RefreshReason) -> Result<RefreshOutcome> {
        let _guard = self.refresh_lock.lock().await;
        {
            let state = self.state.lock().unwrap();
            let already_moved_past = match &reason {
                RefreshReason::NearExpiry { stale_access } => {
                    state.current.token.access_token != *stale_access
                        || !near_expiry(&state.current.token, now_unix())
                }
                RefreshReason::Rejected401 { rejected_bearer } => {
                    state.current.token.access_token != *rejected_bearer
                }
            };
            if already_moved_past {
                return Ok(state.current_origin);
            }
        }
        if self.shutting_down.load(Ordering::Acquire) {
            bail!("OAuth session is shutting down; skipped queued token refresh");
        }

        self.do_refresh(&reason).await
    }

    async fn do_refresh(&self, reason: &RefreshReason) -> Result<RefreshOutcome> {
        let (mut current, mut expected) = {
            let state = self.state.lock().unwrap();
            (state.current.clone(), state.persisted.clone())
        };
        // Take the per-credential cross-process lock *before* touching the
        // token: a refresh another process started either finishes first and is
        // adopted below, or waits for this one. Holding it through the request
        // keeps a rotating refresh token from being replayed by a second
        // process (which a reuse-detecting authorization server answers by
        // revoking the whole token family).
        let guard: Option<Arc<dyn RefreshLock>> = match &self.store {
            Some(store) => {
                let store = Arc::clone(store);
                let guard = tokio::task::spawn_blocking(move || store.lock_for_refresh())
                    .await
                    .map_err(|error| anyhow!("OAuth credential lock task failed: {error}"))?
                    .context("cannot lock the stored OAuth credential")?;
                Some(Arc::from(guard))
            }
            None => None,
        };
        if self.shutting_down.load(Ordering::Acquire) {
            bail!("OAuth session is shutting down; skipped token refresh");
        }
        if let Some(guard) = &guard {
            match load_stored(guard).await? {
                None => {
                    self.mark_relogin_required();
                    bail!("the stored OAuth credential was removed; re-run `kloop mcp login`");
                }
                Some(stored) if stored != expected => {
                    // Another session or process already refreshed, or the user
                    // logged in again: adopt its full credential (including any
                    // rotated client_id or token_endpoint) instead of replaying
                    // the superseded refresh token.
                    self.install_adopted(stored.clone());
                    // A proactive refresh only needs a non-expiring credential
                    // (even if the server extended the same access token's
                    // expiry); a 401 path also needs a different bearer.
                    let adopted_is_usable = !near_expiry(&stored.token, now_unix())
                        && match reason {
                            RefreshReason::NearExpiry { .. } => true,
                            RefreshReason::Rejected401 { rejected_bearer } => {
                                stored.token.access_token != *rejected_bearer
                            }
                        };
                    if adopted_is_usable {
                        return Ok(RefreshOutcome::Adopted);
                    }
                    current = stored.clone();
                    expected = stored;
                }
                Some(_) => {}
            }
        }
        if self.shutting_down.load(Ordering::Acquire) {
            bail!("OAuth session is shutting down; skipped token refresh");
        }

        let Some(refresh_token) = current.token.refresh_token.clone() else {
            self.mark_relogin_required();
            bail!("no refresh token available; re-run `kloop mcp login`");
        };
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("resource", current.resource.as_str()),
        ];
        let resp = token_request(
            &self.http,
            &current.token_endpoint,
            &current.client_id,
            &current.client_auth,
            &form,
        )
        .send()
        .await
        .context("token refresh request failed")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_error_body(resp).await?;
            let definitive = refresh_failure_is_definitive(status.as_u16(), &body);
            let detail = token_error_detail(
                body,
                &current.client_id,
                &current.client_auth,
                &[&refresh_token, &current.token.access_token],
            );
            // Only a definitive rejection means the stored credential is dead:
            // a 5xx/429 from the token endpoint is transient and must not make
            // every later request look like an auth failure.
            if definitive {
                // A browser login can finish while the provider request is
                // pending. Its credential is newer than this rejection, so
                // adopt it instead of demanding another login. A store read
                // error here must not mask the rejection or skip relogin.
                if let Some(guard) = &guard {
                    match load_stored(guard).await {
                        Ok(Some(stored)) if stored != expected => {
                            self.install_adopted(stored);
                            return Ok(RefreshOutcome::Adopted);
                        }
                        Ok(_) => {}
                        Err(error) => {
                            (self.warn)(&format!(
                                "could not re-check stored OAuth credential after refresh rejection: {error:#}"
                            ));
                        }
                    }
                }
                self.mark_relogin_required();
                bail!("token refresh failed: {status}{detail}; re-run `kloop mcp login`");
            }
            bail!("token refresh failed: {status}{detail}; will retry on the next request");
        }
        let parsed: TokenResponse = resp
            .json()
            .await
            .context("token refresh response is not JSON")?;
        let refreshed = OAuthCredential {
            resource: current.resource,
            token_endpoint: current.token_endpoint,
            client_id: current.client_id,
            client_auth: current.client_auth,
            credential_id: current.credential_id,
            token: parsed.into_token(Some(refresh_token), now_unix()),
        };
        if let Some(guard) = &guard {
            match store_refreshed(guard, &expected, &refreshed).await {
                Ok(StoreResult::Stored) => {
                    self.install_refreshed(refreshed);
                    return Ok(RefreshOutcome::Refreshed);
                }
                Ok(StoreResult::Replaced(newer)) => {
                    // The provider rotated the token for us, but a fresh login
                    // landed first. Its full credential wins; never overwrite.
                    self.install_adopted(*newer);
                    return Ok(RefreshOutcome::Adopted);
                }
                Ok(StoreResult::Removed) => {
                    self.mark_relogin_required();
                    bail!("the stored OAuth credential was removed; re-run `kloop mcp login`");
                }
                // Keeping the refreshed token in memory matches the old
                // warning-only behavior without advancing `persisted`, so this
                // process keeps using its rotated refresh token instead of
                // rolling back to the stale on-disk entry. Because the shared
                // store itself is unwritable, other processes cannot be told
                // about the rotation and may still replay the old file until
                // the store error is fixed.
                Err(error) => {
                    (self.warn)(&format!(
                        "could not persist refreshed OAuth token: {error:#}"
                    ));
                    self.install_refreshed_in_memory(refreshed);
                    return Ok(RefreshOutcome::Refreshed);
                }
            }
        }
        self.install_refreshed(refreshed);
        Ok(RefreshOutcome::Refreshed)
    }

    fn install_adopted(&self, credential: OAuthCredential) {
        let mut state = self.state.lock().unwrap();
        state.current = credential.clone();
        state.persisted = credential;
        state.current_origin = RefreshOutcome::Adopted;
        self.needs_relogin.store(false, Ordering::Relaxed);
    }

    fn install_refreshed(&self, credential: OAuthCredential) {
        let mut state = self.state.lock().unwrap();
        state.current = credential.clone();
        state.persisted = credential;
        state.current_origin = RefreshOutcome::Refreshed;
        self.needs_relogin.store(false, Ordering::Relaxed);
    }

    fn install_refreshed_in_memory(&self, credential: OAuthCredential) {
        let mut state = self.state.lock().unwrap();
        state.current = credential;
        state.current_origin = RefreshOutcome::Refreshed;
        self.needs_relogin.store(false, Ordering::Relaxed);
    }
}

async fn load_stored(guard: &Arc<dyn RefreshLock>) -> Result<Option<OAuthCredential>> {
    let guard = Arc::clone(guard);
    tokio::task::spawn_blocking(move || guard.load())
        .await
        .map_err(|error| anyhow!("OAuth credential read task failed: {error}"))?
        .context("cannot read the stored OAuth credential")
}

async fn store_refreshed(
    guard: &Arc<dyn RefreshLock>,
    expected: &OAuthCredential,
    refreshed: &OAuthCredential,
) -> Result<StoreResult> {
    let guard = Arc::clone(guard);
    let expected = expected.clone();
    let refreshed = refreshed.clone();
    tokio::task::spawn_blocking(move || guard.store(&expected, &refreshed))
        .await
        .map_err(|error| anyhow!("OAuth credential write task failed: {error}"))?
        .context("cannot persist the refreshed OAuth credential")
}

/// 只有完整错误对象中的 OAuth 拒绝码才会触发重登。
fn refresh_failure_is_definitive(status: u16, body: &ErrorBody) -> bool {
    let ErrorBody::Json(value) = body else {
        return false;
    };
    matches!(status, 400 | 401)
        && matches!(
            value.get("error").and_then(Value::as_str),
            Some("invalid_grant" | "invalid_client" | "unauthorized_client")
        )
}

#[cfg(test)]
pub(crate) mod test_store {
    use super::*;
    use std::sync::Condvar;

    /// `Send + Sync` blocking lock for in-memory store tests, matching the
    /// cross-process file lock's blocking acquisition and drop-to-release.
    struct BlockingLock {
        state: Mutex<BlockingLockState>,
        ready: Condvar,
    }

    struct BlockingLockState {
        held: bool,
        waiter_notify: Option<tokio::sync::oneshot::Sender<()>>,
    }

    struct BlockingLockGuard(Arc<BlockingLock>);

    impl BlockingLock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(BlockingLockState {
                    held: false,
                    waiter_notify: None,
                }),
                ready: Condvar::new(),
            })
        }

        fn acquire(self: &Arc<Self>) -> BlockingLockGuard {
            let mut state = self.state.lock().unwrap();
            while state.held {
                if let Some(notify) = state.waiter_notify.take() {
                    let _ = notify.send(());
                }
                state = self.ready.wait(state).unwrap();
            }
            state.held = true;
            BlockingLockGuard(Arc::clone(self))
        }

        fn notify_next_waiter(&self) -> tokio::sync::oneshot::Receiver<()> {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.state.lock().unwrap().waiter_notify = Some(tx);
            rx
        }
    }

    impl Drop for BlockingLockGuard {
        fn drop(&mut self) {
            let mut state = self.0.state.lock().unwrap();
            state.held = false;
            self.0.ready.notify_one();
        }
    }

    /// In-memory [`TokenStore`] for session tests: mirrors the CLI's
    /// per-credential refresh lock, CAS rules, and read/write failure modes.
    #[derive(Clone)]
    pub(crate) struct MemoryStore {
        inner: Arc<MemoryStoreInner>,
    }

    struct MemoryStoreInner {
        refresh_lock: Arc<BlockingLock>,
        credential: Mutex<Option<OAuthCredential>>,
        fail_reads: AtomicBool,
        fail_writes: AtomicBool,
        writes: Mutex<usize>,
    }

    impl MemoryStore {
        pub(crate) fn new(credential: Option<OAuthCredential>) -> Self {
            MemoryStore {
                inner: Arc::new(MemoryStoreInner {
                    refresh_lock: BlockingLock::new(),
                    credential: Mutex::new(credential),
                    fail_reads: AtomicBool::new(false),
                    fail_writes: AtomicBool::new(false),
                    writes: Mutex::new(0),
                }),
            }
        }

        pub(crate) fn failing_writes(credential: OAuthCredential) -> Self {
            let store = Self::new(Some(credential));
            store.set_fail_writes(true);
            store
        }

        pub(crate) fn set_credential(&self, credential: Option<OAuthCredential>) {
            *self.inner.credential.lock().unwrap() = credential;
        }

        pub(crate) fn set_fail_reads(&self, fail: bool) {
            self.inner.fail_reads.store(fail, Ordering::Relaxed);
        }

        pub(crate) fn set_fail_writes(&self, fail: bool) {
            self.inner.fail_writes.store(fail, Ordering::Relaxed);
        }

        pub(crate) fn notify_next_waiter(&self) -> tokio::sync::oneshot::Receiver<()> {
            self.inner.refresh_lock.notify_next_waiter()
        }

        pub(crate) fn stored(&self) -> Option<OAuthCredential> {
            self.inner.credential.lock().unwrap().clone()
        }

        pub(crate) fn write_count(&self) -> usize {
            *self.inner.writes.lock().unwrap()
        }
    }

    struct MemoryLock {
        inner: Arc<MemoryStoreInner>,
        _guard: BlockingLockGuard,
    }

    impl TokenStore for MemoryStore {
        fn lock_for_refresh(&self) -> Result<Box<dyn RefreshLock>> {
            let guard = self.inner.refresh_lock.acquire();
            Ok(Box::new(MemoryLock {
                inner: Arc::clone(&self.inner),
                _guard: guard,
            }))
        }
    }

    impl RefreshLock for MemoryLock {
        fn load(&self) -> Result<Option<OAuthCredential>> {
            if self.inner.fail_reads.load(Ordering::Relaxed) {
                bail!("store unreadable");
            }
            Ok(self.inner.credential.lock().unwrap().clone())
        }

        fn store(&self, expected: &OAuthCredential, new: &OAuthCredential) -> Result<StoreResult> {
            if self.inner.fail_writes.load(Ordering::Relaxed) {
                bail!("disk full");
            }
            let mut stored = self.inner.credential.lock().unwrap();
            match stored.as_ref() {
                None => Ok(StoreResult::Removed),
                Some(current) if current != expected => {
                    Ok(StoreResult::Replaced(Box::new(current.clone())))
                }
                Some(_) => {
                    *stored = Some(new.clone());
                    *self.inner.writes.lock().unwrap() += 1;
                    Ok(StoreResult::Stored)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_store::MemoryStore;
    use super::*;
    use std::sync::Arc;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::body_string_contains;
    use wiremock::matchers::method;
    use wiremock::matchers::path;

    fn expired(access: &str, refresh: &str) -> OAuthToken {
        OAuthToken {
            access_token: access.into(),
            refresh_token: Some(refresh.into()),
            expires_at: Some(0),
            scope: None,
        }
    }

    fn fresh(access: &str, refresh: &str) -> OAuthToken {
        OAuthToken {
            access_token: access.into(),
            refresh_token: Some(refresh.into()),
            expires_at: Some(now_unix() + 3600),
            scope: None,
        }
    }

    fn credential(
        endpoint: impl Into<String>,
        client_id: &str,
        token: OAuthToken,
    ) -> OAuthCredential {
        OAuthCredential {
            resource: "https://mcp.example.com/mcp".into(),
            client_auth: Default::default(),
            credential_id: "cred-test".into(),
            token_endpoint: endpoint.into(),
            client_id: client_id.into(),
            token,
        }
    }

    fn test_session(
        endpoint: String,
        token: OAuthToken,
        store: Option<MemoryStore>,
    ) -> Arc<OAuthSession> {
        let store = store.map(|store| Arc::new(store) as Arc<dyn TokenStore>);
        Arc::new(OAuthSession::new(
            OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token,
                resource: "https://mcp.example.com/mcp".into(),
            },
            store,
            Box::new(|_| {}),
        ))
    }

    #[test]
    fn challenges_are_split_by_the_grammar() {
        /// Scheme, metadata address, scope; empty for absent.
        type Expected = &'static [(&'static str, &'static str, &'static str)];
        let cases: [(&str, Expected); 8] = [
            (
                r#"Bearer resource_metadata="https://h/prm", scope="a b""#,
                &[("bearer", "https://h/prm", "a b")],
            ),
            // Bare tokens, spaces around `=`, names in any case.
            (
                "BEARER Realm=x, RESOURCE_METADATA = https://h/prm error=y",
                &[("bearer", "https://h/prm", "")],
            ),
            // A name inside another value is text, commas and quotes included.
            (
                r#"Bearer error_description="no \"scope=x\", see resource_metadata=y", scope=z"#,
                &[("bearer", "", "z")],
            ),
            // Several challenges in one field keep their own parameters.
            (
                r#"Bearer scope="a", DPoP scope="b", resource_metadata="u", Bearer realm="r""#,
                &[("bearer", "", "a"), ("dpop", "u", "b"), ("bearer", "", "")],
            ),
            (
                r#"Bearer scope="never closed"#,
                &[("bearer", "", "never closed")],
            ),
            ("Bearer scope=", &[("bearer", "", "")]),
            (" , Negotiate", &[("negotiate", "", "")]),
            ("scope=x", &[]),
        ];
        for (header, expected) in cases {
            let some = |text: &str| (!text.is_empty()).then(|| text.to_string());
            let expected: Vec<_> = expected
                .iter()
                .map(|(scheme, metadata_url, scope)| Challenge {
                    scheme: scheme.to_string(),
                    metadata_url: some(metadata_url),
                    scope: some(scope),
                })
                .collect();
            assert_eq!(parse_challenges(header), expected, "{header}");
        }
    }

    #[test]
    fn as_metadata_candidates_are_path_aware() {
        // Path-scoped issuer: the three MCP lists in its order, then ours.
        assert_eq!(
            as_metadata_candidates("https://as.example.com/tenant1").unwrap(),
            vec![
                "https://as.example.com/.well-known/oauth-authorization-server/tenant1",
                "https://as.example.com/.well-known/openid-configuration/tenant1",
                "https://as.example.com/tenant1/.well-known/openid-configuration",
                "https://as.example.com/tenant1/.well-known/oauth-authorization-server",
            ]
        );
        // Bare origin: just the two roots.
        assert_eq!(
            as_metadata_candidates("https://as.example.com").unwrap(),
            vec![
                "https://as.example.com/.well-known/oauth-authorization-server",
                "https://as.example.com/.well-known/openid-configuration",
            ]
        );
    }

    fn metadata_with(
        authorization_endpoint: &str,
        token_endpoint: &str,
        registration_endpoint: Option<&str>,
    ) -> AuthServerMetadata {
        AuthServerMetadata {
            issuer: "https://as.example.com".to_string(),
            iss_in_redirect: false,
            authorization_endpoint: authorization_endpoint.to_string(),
            token_endpoint: token_endpoint.to_string(),
            registration_endpoint: registration_endpoint.map(str::to_string),
            token_auth_methods: None,
        }
    }

    /// A login against a server that does not name itself in redirects.
    fn redirect(state: &str) -> ExpectedRedirect<'_> {
        ExpectedRedirect {
            state,
            issuer: "https://as.example.com",
            iss_required: false,
        }
    }

    #[test]
    fn metadata_endpoints_accept_http_and_https() {
        for endpoint in [
            "https://as.example.com/authorize",
            "http://as.example.com/authorize",
            "http://127.0.0.1:5000/callback",
            "http://[::1]:5000/callback",
            "http://localhost:5000/callback",
        ] {
            assert!(
                validate_as_metadata(&metadata_with(endpoint, endpoint, Some(endpoint))).is_ok(),
                "{endpoint}"
            );
        }
    }

    #[test]
    fn metadata_endpoints_reject_non_web_schemes() {
        const WEB: &str = "https://as.example.com/ok";
        for endpoint in [
            "file:///etc/passwd",
            "FILE:///tmp/authorize",
            "smb://host/share",
            "javascript:alert(1)",
            "kloop://open",
        ] {
            let scheme = Url::parse(endpoint).unwrap().scheme().to_string();
            let err =
                |meta: &AuthServerMetadata| validate_as_metadata(meta).unwrap_err().to_string();

            let authorize = err(&metadata_with(endpoint, WEB, Some(WEB)));
            assert!(authorize.contains("authorization_endpoint"), "{authorize}");
            assert!(authorize.contains(&format!("'{scheme}'")), "{authorize}");

            let token = err(&metadata_with(WEB, endpoint, Some(WEB)));
            assert!(token.contains("token_endpoint"), "{token}");
            assert!(token.contains(&format!("'{scheme}'")), "{token}");

            let register = err(&metadata_with(WEB, WEB, Some(endpoint)));
            assert!(register.contains("registration_endpoint"), "{register}");
            assert!(register.contains(&format!("'{scheme}'")), "{register}");
        }
    }

    #[test]
    fn non_web_endpoint_errors_do_not_echo_the_url() {
        let err = validate_as_metadata(&metadata_with(
            "file:///tmp/authorize?secret=query-token",
            "https://as.example.com/token",
            None,
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("authorization_endpoint"), "{err}");
        assert!(!err.contains("secret"), "{err}");
        assert!(!err.contains("/tmp/authorize"), "{err}");
    }

    #[test]
    fn metadata_endpoints_must_be_absolute_urls() {
        let err = validate_as_metadata(&metadata_with(
            "not a url",
            "https://as.example.com/ok",
            None,
        ))
        .unwrap_err()
        .to_string();
        assert!(err.contains("invalid authorization_endpoint"), "{err}");
        assert!(err.contains("relative URL without a base"), "{err}");
    }

    #[test]
    fn pkce_challenge_is_sha256_of_verifier() {
        let pkce = generate_pkce().unwrap();
        let expect = URL_SAFE_NO_PAD.encode(Sha256::digest(pkce.verifier.as_bytes()));
        assert_eq!(pkce.challenge, expect);
        // base64url, no padding.
        assert!(!pkce.challenge.contains('='));
        assert!(!pkce.verifier.contains('='));
    }

    #[test]
    fn authorize_url_carries_pkce_state_and_resource() {
        let url = build_authorize_url(
            "https://as.example.com/authorize",
            "client-123",
            "http://127.0.0.1:5000/callback",
            "chal",
            "state-xyz",
            Some("read write"),
            "https://mcp.example.com/mcp",
        )
        .unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "client-123");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:5000/callback");
        assert_eq!(q["code_challenge"], "chal");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["state"], "state-xyz");
        assert_eq!(q["scope"], "read write");
        assert_eq!(q["resource"], "https://mcp.example.com/mcp");
    }

    #[test]
    fn into_token_makes_expiry_absolute_and_keeps_prev_refresh() {
        let resp = TokenResponse {
            access_token: "a".into(),
            refresh_token: None,
            expires_in: Some(3600),
            scope: Some("s".into()),
        };
        let token = resp.into_token(Some("old-refresh".into()), 1000);
        assert_eq!(token.expires_at, Some(4600));
        assert_eq!(token.refresh_token.as_deref(), Some("old-refresh"));
    }

    #[test]
    fn near_expiry_respects_skew_and_missing_expiry() {
        let with_exp = |exp| OAuthToken {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: exp,
            scope: None,
        };
        assert!(near_expiry(&with_exp(Some(1000)), 1000 - REFRESH_SKEW_SECS));
        assert!(!near_expiry(
            &with_exp(Some(1000)),
            1000 - REFRESH_SKEW_SECS - 1
        ));
        // No expiry advertised ⇒ never proactively refreshed.
        assert!(!near_expiry(&with_exp(None), u64::MAX));
    }

    #[tokio::test]
    async fn discovery_walks_prm_then_path_aware_as_metadata() {
        let server = MockServer::start().await;
        let base = server.uri();
        // Unauthenticated GET to the server URL → 401 pointing at the PRM.
        Mock::given(method("GET"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(401).insert_header(
                    "www-authenticate",
                    format!(
                        "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
                    )
                    .as_str(),
                ),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-protected-resource"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "resource": format!("{base}/mcp"),
                "authorization_servers": [format!("{base}/tenant")],
                "scopes_supported": ["mcp.read"],
            })))
            .mount(&server)
            .await;
        // Only the path-aware variant is served (the legacy nested one 404s).
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server/tenant"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": format!("{base}/tenant"),
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"],
                "registration_endpoint": format!("{base}/register"),
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let Discovery {
            meta,
            scope,
            resource,
        } = discover(&http, &format!("{base}/mcp")).await.unwrap();
        assert_eq!(meta.authorization_endpoint, format!("{base}/authorize"));
        assert_eq!(meta.token_endpoint, format!("{base}/token"));
        assert_eq!(meta.registration_endpoint, Some(format!("{base}/register")));
        assert_eq!(scope.as_deref(), Some("mcp.read"));
        assert_eq!(resource, format!("{base}/mcp"));
    }

    #[tokio::test]
    async fn discovery_rejects_a_non_web_endpoint_instead_of_falling_back() {
        let server = MockServer::start().await;
        let base = server.uri();
        // No PRM is served, so discovery falls back to the origin's AS metadata.
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": base.clone(),
                "authorization_endpoint": "file:///tmp/authorize",
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"],
            })))
            .mount(&server)
            .await;
        // The OIDC fallback is valid; it must not be used to paper over the
        // first document's non-web endpoint.
        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": base.clone(),
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"],
            })))
            .expect(0)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let err = discover(&http, &format!("{base}/mcp"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("authorization_endpoint"), "{err}");
        assert!(err.contains("'file'"), "{err}");
    }

    /// `fetch_as_metadata` must keep the parse reason visible. Flattening the
    /// validation error through `.context()` shows only the field name, and a
    /// unit test on the validator alone would not catch it.
    #[tokio::test]
    async fn discovery_reports_the_url_parse_reason_without_echoing_the_endpoint() {
        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": base.clone(),
                "authorization_endpoint": "not a url?secret=query-token",
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"],
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let err = discover(&http, &format!("{base}/mcp"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid authorization_endpoint"), "{err}");
        assert!(err.contains("relative URL without a base"), "{err}");
        assert!(!err.contains("secret"), "{err}");
    }

    async fn serve_metadata(server: &MockServer, at: &str, issuer: Value) {
        let base = server.uri();
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{base}{at}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"],
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn metadata_of_another_issuer_is_refused() {
        for (named, reason) in [
            (
                json!("https://honest.example\u{1b}[2J"),
                "issuer an invalid URL",
            ),
            (
                json!("https://honest.example"),
                "issuer https://honest.example/",
            ),
            (json!(null), "no issuer"),
            // Simple string comparison: no trailing-slash forgiveness. Both
            // look the same once shown, so the error has to say so.
            (json!("{base}/"), "in another spelling"),
        ] {
            let server = MockServer::start().await;
            let base = server.uri();
            let named = match named.as_str() {
                Some(text) => json!(text.replace("{base}", &base)),
                None => named,
            };
            serve_metadata(&server, "/.well-known/oauth-authorization-server", named).await;
            let err = fetch_as_metadata(&reqwest::Client::new(), &[&base])
                .await
                .unwrap_err()
                .to_string();
            let reason = format!("{reason}, expected exactly {base}/");
            assert!(err.contains(&reason), "{reason}: {err}");
            assert!(!err.contains('\u{1b}'), "{err:?}");
        }
    }

    #[tokio::test]
    async fn issuer_diagnostics_hide_url_credentials() {
        let server = MockServer::start().await;
        let base = server.uri();
        let expected = base.replacen("://", "://expected-user:expected-password@", 1);
        let expected = format!("{expected}/tenant?expected-query#expected-fragment");
        let named =
            "https://named-user:named-password@other.example/tenant?named-query#named-fragment";
        serve_metadata(
            &server,
            "/.well-known/oauth-authorization-server/tenant",
            json!(named),
        )
        .await;

        let error = fetch_as_metadata(&reqwest::Client::new(), &[&expected])
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!(
                "metadata names issuer https://other.example/tenant?…, \
                 expected exactly {base}/tenant?…"
            )),
            "{error}"
        );
        for hidden in ["user", "password", "query", "fragment"] {
            assert!(!error.contains(&format!("expected-{hidden}")), "{error}");
            assert!(!error.contains(&format!("named-{hidden}")), "{error}");
        }

        let error = as_metadata_candidates("https://[invalid?malformed-query")
            .unwrap_err()
            .to_string();
        assert_eq!(error, "invalid issuer URL: invalid IPv6 address");

        let (mut browser, mut callback) = tokio::io::duplex(4096);
        browser
            .write_all(b"GET /callback?code=c&state=st&iss=other HTTP/1.1\r\n")
            .await
            .unwrap();
        let expected = ExpectedRedirect {
            state: "st",
            issuer: &expected,
            iss_required: true,
        };
        let error = handle_callback_connection(&mut callback, expected)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("started with ({base}/tenant?…)")),
            "{error}"
        );
        assert!(!error.contains("expected-"), "{error}");
    }

    /// No `WWW-Authenticate` on the GET (here a 404, commonly a 405): the
    /// metadata at the endpoint's own path wins over the origin's.
    #[tokio::test]
    async fn resource_metadata_is_found_under_the_endpoint_path() {
        for (at, found) in [
            ("/.well-known/oauth-protected-resource/v1/mcp", "tenant"),
            ("/.well-known/oauth-protected-resource", "tenant"),
            ("/nowhere", ""),
        ] {
            let server = MockServer::start().await;
            let base = server.uri();
            Mock::given(method("GET"))
                .and(path(at))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "resource": format!("{base}/v1/mcp"),
                    "authorization_servers": [format!("{base}/tenant")],
                })))
                .mount(&server)
                .await;
            let well_known = "/.well-known/oauth-authorization-server";
            let tenant = format!("{well_known}/tenant");
            serve_metadata(&server, &tenant, json!(format!("{base}/tenant"))).await;
            // The guessed origin may be spelled with a slash, and that spelling
            // is then what the redirect has to repeat.
            serve_metadata(&server, well_known, json!(format!("{base}/"))).await;
            let discovered = discover(&reqwest::Client::new(), &format!("{base}/v1/mcp/"))
                .await
                .unwrap();
            assert_eq!(discovered.meta.issuer, format!("{base}/{found}"), "{at}");
        }
    }

    /// Serves resource metadata for `resource` at exactly `at` (path and
    /// query), pointing at the authorization server `{base}/{tenant}`.
    async fn serve_resource(server: &MockServer, at: &str, resource: String, tenant: &str) {
        let base = server.uri();
        let at = at.to_string();
        let issuer = format!("{base}/{tenant}");
        let well_known = format!("/.well-known/oauth-authorization-server/{tenant}");
        serve_metadata(server, &well_known, json!(issuer)).await;
        Mock::given(method("GET"))
            .and(move |request: &wiremock::Request| request.url[url::Position::BeforePath..] == *at)
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "resource": resource,
                "authorization_servers": [issuer],
            })))
            .mount(server)
            .await;
    }

    async fn discovered_issuer(server: &MockServer, endpoint: &str) -> Result<String> {
        let url = format!("{}{endpoint}", server.uri());
        let found = discover(&reqwest::Client::new(), &url).await?;
        Ok(found.meta.issuer.replace(&server.uri(), ""))
    }

    /// A 401 to `verb` on `/mcp` that offers `Basic` in a field of its own
    /// before the `Bearer` one naming `metadata`.
    fn challenge(verb: &str, metadata: &str) -> Mock {
        let bearer = format!("Bearer resource_metadata=\"{metadata}\"");
        Mock::given(method(verb)).and(path("/mcp")).respond_with(
            ResponseTemplate::new(401)
                .append_header("www-authenticate", "Basic realm=\"r\"")
                .append_header("www-authenticate", bearer.as_str()),
        )
    }

    /// `server/discover` is public, GET is not served, and the document is at
    /// an address only the challenge to a protected request gives away.
    #[tokio::test]
    async fn a_challenge_sent_only_to_a_protected_post_is_enough() {
        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("POST"))
            .and(wiremock::matchers::header("mcp-method", "server/discover"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        challenge("POST", &format!("{base}/elsewhere"))
            .mount(&server)
            .await;
        serve_resource(&server, "/elsewhere", format!("{base}/mcp"), "as").await;
        assert_eq!(discovered_issuer(&server, "/mcp").await.unwrap(), "/as");
    }

    /// The address in the first challenge is gone or has another resource's
    /// document. The one in the answer to GET and the well-known one still count.
    #[tokio::test]
    async fn an_unusable_challenged_address_does_not_end_the_search() {
        let well_known = "/.well-known/oauth-protected-resource/mcp";
        for stale in ["/gone", "/foreign"] {
            for good in ["/good", well_known] {
                let server = MockServer::start().await;
                let base = server.uri();
                serve_resource(&server, "/foreign", format!("{base}/other"), "wrong").await;
                serve_resource(&server, good, format!("{base}/mcp"), "right").await;
                challenge("POST", &format!("{base}{stale}"))
                    .mount(&server)
                    .await;
                if good == "/good" {
                    challenge("GET", &format!("{base}{good}"))
                        .mount(&server)
                        .await;
                }
                let issuer = discovered_issuer(&server, "/mcp").await.unwrap();
                assert_eq!(issuer, "/right", "{stale} {good}");
            }
        }
    }

    /// Each unusable address is named once, without what its query may hold.
    #[tokio::test]
    async fn failed_discovery_names_addresses_without_their_queries() {
        let server = MockServer::start().await;
        let base = server.uri();
        // The well-known address is challenged with, too, and then not repeated.
        let own = "/.well-known/oauth-protected-resource/mcp?key=SECRET";
        serve_resource(&server, own, format!("{base}/other"), "wrong").await;
        for (verb, at) in [("POST", own), ("GET", "/foreign?sig=SECRET")] {
            challenge(verb, &format!("{base}{at}")).mount(&server).await;
        }
        let other = format!("{}/other?sig=SECRET", base.replace("//", "//u:SECRET@"));
        serve_resource(&server, "/foreign?sig=SECRET", other, "wrong").await;
        let error = discovered_issuer(&server, "/mcp?key=SECRET")
            .await
            .unwrap_err();
        let error = format!("{error:#}").replace(&base, "");
        let not_found = "HTTP status client error (404 Not Found)";
        let prm = "/.well-known/oauth-protected-resource";
        assert_eq!(
            error,
            format!(
                "/.well-known/openid-configuration: 404 Not Found (no usable \
                 protected-resource metadata: {prm}/mcp?…: metadata is for \
                 /other, not for this server; /foreign?…: metadata is for \
                 /other?…, not for this server; {prm}: {not_found})"
            )
        );
    }

    /// The query tells tenants apart, in the address asked and in the name
    /// the document must carry.
    #[tokio::test]
    async fn resource_metadata_lookup_keeps_the_query() {
        let server = MockServer::start().await;
        let base = server.uri();
        let well_known = "/.well-known/oauth-protected-resource";
        for tenant in ["a", "b"] {
            let at = format!("{well_known}/mcp?tenant={tenant}");
            let resource = format!("{base}/mcp?tenant={tenant}");
            serve_resource(&server, &at, resource, tenant).await;
        }
        serve_resource(
            &server,
            &format!("{well_known}/mcp"),
            format!("{base}/mcp"),
            "none",
        )
        .await;
        for (endpoint, issuer) in [("/mcp?tenant=b", "/b"), ("/mcp", "/none")] {
            assert_eq!(discovered_issuer(&server, endpoint).await.unwrap(), issuer);
        }
    }

    /// A document about something else does not get to choose the
    /// authorization server; the next candidate does.
    #[tokio::test]
    async fn metadata_of_another_resource_is_not_used() {
        let server = MockServer::start().await;
        let base = server.uri();
        let well_known = "/.well-known/oauth-protected-resource";
        let own = format!("{well_known}/mcp");
        serve_resource(&server, &own, format!("{base}/other"), "wrong").await;
        let error = discovered_issuer(&server, "/mcp").await.unwrap_err();
        assert!(error.to_string().contains("/other"), "{error}");
        serve_resource(&server, well_known, base.clone(), "right").await;
        assert_eq!(discovered_issuer(&server, "/mcp").await.unwrap(), "/right");
    }

    #[test]
    fn a_resource_covers_its_endpoint_or_its_whole_origin() {
        let server = Url::parse("https://h.example/v1/mcp?t=1").unwrap();
        for (resource, covers) in [
            ("https://h.example/v1/mcp?t=1", true),
            ("https://H.example:443/v1/mcp/?t=1", true),
            ("https://h.example", true),
            ("https://h.example/", true),
            ("https://h.example/v1/mcp", false),
            ("https://h.example/v1/mcp?t=2", false),
            ("https://h.example/v1", false),
            ("https://h.example?t=1", false),
            ("http://h.example", false),
            ("https://other.example/v1/mcp?t=1", false),
            ("h.example", false),
        ] {
            assert_eq!(covers_endpoint(resource, &server), covers, "{resource}");
        }
    }

    /// The first variant ignores the tenant and answers for the root issuer;
    /// the nested one has the right document.
    #[tokio::test]
    async fn a_mismatched_variant_does_not_hide_the_matching_one() {
        let server = MockServer::start().await;
        let base = server.uri();
        let nested = "/tenant/.well-known/oauth-authorization-server";
        let root = "/.well-known/oauth-authorization-server/tenant";
        serve_metadata(&server, root, json!(base)).await;
        serve_metadata(&server, nested, json!(format!("{base}/tenant"))).await;
        let meta = fetch_as_metadata(&reqwest::Client::new(), &[&format!("{base}/tenant")])
            .await
            .unwrap();
        assert_eq!(
            meta,
            AuthServerMetadata {
                issuer: format!("{base}/tenant"),
                iss_in_redirect: false,
                authorization_endpoint: format!("{base}{nested}/authorize"),
                token_endpoint: format!("{base}/token"),
                registration_endpoint: None,
                token_auth_methods: None,
            }
        );
    }

    async fn serve_body(server: &MockServer, at: &str, status: u16, body: String) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(server)
            .await;
    }

    /// Whatever is wrong with the first document, the next address is asked,
    /// and if that has nothing either the error names what was wrong.
    #[tokio::test]
    async fn every_unusable_resource_document_leads_to_the_next_address() {
        let well_known = "/.well-known/oauth-protected-resource";
        for (status, body, reason) in [
            (404, "", "404"),
            (500, "{}", "500"),
            (200, "<html>", "is not JSON"),
            (200, "[]", "has no resource"),
            (
                200,
                r#"{"authorization_servers":["{base}/x"]}"#,
                "has no resource",
            ),
            (
                200,
                r#"{"resource":"{base}/mcp"}"#,
                "no authorization_servers",
            ),
            (
                200,
                r#"{"resource":"{base}/mcp","authorization_servers":[]}"#,
                "no authorization_servers",
            ),
            (
                200,
                r#"{"resource":"{base}/mcp","authorization_servers":"{base}/x"}"#,
                "no authorization_servers",
            ),
        ] {
            let server = MockServer::start().await;
            let base = server.uri();
            let body = body.replace("{base}", &base);
            serve_body(&server, &format!("{well_known}/mcp"), status, body.clone()).await;
            let error = discovered_issuer(&server, "/mcp").await.unwrap_err();
            assert!(error.to_string().contains(reason), "{body}: {error}");
            serve_resource(&server, well_known, base, "right").await;
            let issuer = discovered_issuer(&server, "/mcp").await.unwrap();
            assert_eq!(issuer, "/right", "{status} {body}");
        }
    }

    /// The same for the authorization server's own metadata. PKCE counts as
    /// part of a usable document: MCP forbids going on without it.
    #[tokio::test]
    async fn every_unusable_server_document_leads_to_the_next_address() {
        let endpoints = r#""authorization_endpoint":"{base}/a","token_endpoint":"{base}/t""#;
        let s256 = r#""code_challenge_methods_supported":["S256"]"#;
        let issuer = r#""issuer":"{base}""#;
        for (status, body, reason) in [
            (500, String::new(), "500"),
            (200, "<html>".into(), "invalid JSON"),
            (200, "[]".into(), "no issuer"),
            (200, format!("{{{endpoints},{s256}}}"), "no issuer"),
            (
                200,
                format!("{{{issuer},{s256}}}"),
                "no authorization_endpoint",
            ),
            (200, format!("{{{issuer},{endpoints}}}"), "PKCE"),
            (
                200,
                format!(r#"{{{issuer},{endpoints},"code_challenge_methods_supported":["plain"]}}"#),
                "PKCE",
            ),
        ] {
            let server = MockServer::start().await;
            let base = server.uri();
            let body = body.replace("{base}", &base);
            let first = "/.well-known/oauth-authorization-server";
            let second = "/.well-known/openid-configuration";
            serve_body(&server, first, status, body.clone()).await;
            // A 404 at the next address does not hide what was wrong here.
            if status == 200 && body.starts_with(['{', '[']) {
                let error = discovered_issuer(&server, "/mcp").await.unwrap_err();
                assert!(error.to_string().contains(reason), "{body}: {error}");
            }
            serve_metadata(&server, second, json!(base)).await;
            let found = discover(&reqwest::Client::new(), &format!("{base}/mcp")).await;
            let endpoint = found.unwrap().meta.authorization_endpoint;
            assert_eq!(endpoint, format!("{base}{second}/authorize"), "{body}");
        }
    }

    /// The first server named is preferred, not required.
    #[tokio::test]
    async fn the_next_authorization_server_is_used_when_the_first_is_down() {
        let server = MockServer::start().await;
        let base = server.uri();
        let body = json!({
            "resource": format!("{base}/mcp"),
            "authorization_servers": [format!("{base}/one"), format!("{base}/two")],
        });
        let prm = "/.well-known/oauth-protected-resource/mcp";
        serve_body(&server, prm, 200, body.to_string()).await;
        let well_known = "/.well-known/oauth-authorization-server";
        let error = discovered_issuer(&server, "/mcp").await.unwrap_err();
        assert!(error.to_string().contains("/one"), "{error}");
        for name in ["two", "one"] {
            let issuer = format!("{base}/{name}");
            serve_metadata(&server, &format!("{well_known}/{name}"), json!(issuer)).await;
            let found = discovered_issuer(&server, "/mcp").await.unwrap();
            assert_eq!(found, format!("/{name}"));
        }
    }

    /// A challenge's scope goes with its own document only: not with one another
    /// challenge led to.
    #[tokio::test]
    async fn a_scope_stays_with_the_challenge_that_asked_for_it() {
        for (gone, expected) in [("", Some("two")), ("/two", None)] {
            let server = MockServer::start().await;
            let base = server.uri();
            let bearer = format!(
                "Bearer scope=\"one\", Bearer scope=\"two\", resource_metadata=\"{base}/two\", \
                 Bearer resource_metadata=\"{base}/three\""
            );
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(401).insert_header("www-authenticate", bearer.as_str()),
                )
                .mount(&server)
                .await;
            for at in ["/two", "/three"] {
                if at != gone {
                    serve_resource(&server, at, format!("{base}/mcp"), "as").await;
                }
            }
            let found = discover(&reqwest::Client::new(), &format!("{base}/mcp")).await;
            assert_eq!(found.unwrap().scope.as_deref(), expected);
        }
    }

    /// A document whose authorization servers are all unusable is no better
    /// than none, except that it rules out guessing.
    #[tokio::test]
    async fn dead_authorization_servers_lead_to_the_next_document() {
        let server = MockServer::start().await;
        let base = server.uri();
        let stale = json!({
            "resource": format!("{base}/mcp"),
            "authorization_servers": [format!("{base}/dead")],
        });
        let well_known = "/.well-known/oauth-protected-resource";
        challenge("POST", &format!("{base}/stale"))
            .mount(&server)
            .await;
        serve_body(&server, "/stale", 200, stale.to_string()).await;
        // Usable, but nobody named it.
        let origin = "/.well-known/oauth-authorization-server";
        serve_metadata(&server, origin, json!(base)).await;
        let error = discovered_issuer(&server, "/mcp").await.unwrap_err();
        let error = error.to_string().replace(&base, "");
        assert!(error.contains("/stale: /dead/.well-known/"), "{error}");
        serve_resource(&server, well_known, base, "right").await;
        assert_eq!(discovered_issuer(&server, "/mcp").await.unwrap(), "/right");
    }

    /// The scope: the challenge's, then the resource document's, then none. The
    /// authorization server's own list never counts.
    #[tokio::test]
    async fn the_scope_comes_from_the_challenge_then_the_resource() {
        for (challenged, listed, expected) in [
            (Some("a b"), Some(json!(["c"])), Some("a b")),
            (None, Some(json!(["c", "d"])), Some("c d")),
            (None, Some(json!([])), None),
            (None, None, None),
        ] {
            let server = MockServer::start().await;
            let base = server.uri();
            let bearer = match challenged {
                Some(scope) => format!("Bearer scope=\"{scope}\""),
                None => "Bearer".to_string(),
            };
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(401).insert_header("www-authenticate", bearer.as_str()),
                )
                .mount(&server)
                .await;
            let mut body = json!({
                "resource": format!("{base}/mcp"),
                "authorization_servers": [base.clone()],
            });
            if let Some(listed) = listed {
                body["scopes_supported"] = listed;
            }
            let prm = "/.well-known/oauth-protected-resource/mcp";
            serve_body(&server, prm, 200, body.to_string()).await;
            let metadata = json!({
                "issuer": base.clone(),
                "authorization_endpoint": format!("{base}/a"),
                "token_endpoint": format!("{base}/t"),
                "code_challenge_methods_supported": ["S256"],
                "scopes_supported": ["everything"],
            });
            let well_known = "/.well-known/oauth-authorization-server";
            serve_body(&server, well_known, 200, metadata.to_string()).await;
            let found = discover(&reqwest::Client::new(), &format!("{base}/mcp")).await;
            assert_eq!(found.unwrap().scope.as_deref(), expected);
        }
    }

    async fn register(
        supported: Option<&[&str]>,
        status: u16,
        response: Value,
    ) -> (Result<(String, ClientAuth)>, Value) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(response))
            .mount(&server)
            .await;
        let supported: Option<Vec<String>> =
            supported.map(|methods| methods.iter().map(|m| m.to_string()).collect());
        let registered = register_client(
            &reqwest::Client::new(),
            &server.uri(),
            "http://127.0.0.1:9/callback",
            supported.as_deref(),
        )
        .await;
        let request = &server.received_requests().await.unwrap()[0];
        (registered, serde_json::from_slice(&request.body).unwrap())
    }

    /// A public client wherever the server takes one; otherwise the secret it
    /// hands out is kept, in the way the server says to send it.
    #[tokio::test]
    async fn dynamic_registration_settles_how_the_client_authenticates() {
        let secret = || "s3".to_string();
        let both: &[&str] = &["client_secret_basic", "client_secret_post"];
        for (supported, asked, response, expected) in [
            // No list means the default method (RFC 8414 §2).
            (
                None,
                "client_secret_basic",
                json!({"client_secret": "s3"}),
                ClientAuth::Basic(secret()),
            ),
            (None, "client_secret_basic", json!({}), ClientAuth::Public),
            // A secret nobody needs is not used.
            (
                Some(&["client_secret_basic", "none"][..]),
                "none",
                json!({"client_secret": "s3"}),
                ClientAuth::Public,
            ),
            (
                Some(both),
                "client_secret_post",
                json!({"client_secret": "s3"}),
                ClientAuth::Post(secret()),
            ),
            (
                Some(both),
                "client_secret_post",
                json!({"client_secret": "s3", "token_endpoint_auth_method": "client_secret_basic"}),
                ClientAuth::Basic(secret()),
            ),
        ] {
            let mut response = response;
            response["client_id"] = json!("dcr-1");
            let (registered, request) = register(supported, 201, response).await;
            assert_eq!(registered.unwrap(), ("dcr-1".to_string(), expected));
            assert_eq!(
                request,
                json!({
                    "client_name": "kloop",
                    "application_type": "native",
                    "redirect_uris": ["http://127.0.0.1:9/callback"],
                    "grant_types": ["authorization_code", "refresh_token"],
                    "response_types": ["code"],
                    "token_endpoint_auth_method": asked,
                })
            );
        }
    }

    #[tokio::test]
    async fn a_failed_registration_says_why() {
        for (status, response, reason) in [
            (
                400,
                json!({"error": "invalid_redirect_uri", "error_description": "no loopback"}),
                "no loopback",
            ),
            (201, json!({}), "no client_id"),
            (
                201,
                json!({"client_id": "c", "token_endpoint_auth_method": "client_secret_post"}),
                "returned none",
            ),
            (
                201,
                json!({"client_id": "c", "token_endpoint_auth_method": "private_key_jwt"}),
                "private_key_jwt",
            ),
        ] {
            let (registered, _) = register(None, status, response).await;
            let error = registered.unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
    }

    /// Neither token request follows a redirect, and neither error shows what
    /// was sent, in any of the forms it was sent in.
    #[tokio::test]
    async fn token_requests_keep_their_secrets() {
        let (code, verifier, refresh) = ("ZQ/1", "ZQ/2", "ZQ/3");
        for auth in [
            ClientAuth::Post("ZQ/4".into()),
            ClientAuth::Basic("ZQ/4".into()),
        ] {
            for redirects in [true, false] {
                let elsewhere = MockServer::start().await;
                let server = MockServer::start().await;
                let target = elsewhere.uri();
                Mock::given(method("POST"))
                    .respond_with(move |request: &wiremock::Request| {
                        if redirects {
                            return ResponseTemplate::new(307)
                                .insert_header("location", target.as_str());
                        }
                        // A gateway that echoes the request, raw and decoded.
                        let body = String::from_utf8(request.body.clone()).unwrap();
                        let decoded: Vec<_> = url::form_urlencoded::parse(body.as_bytes())
                            .map(|(name, value)| format!("{name}={value}"))
                            .collect();
                        let header = request.headers.get("authorization");
                        ResponseTemplate::new(400).set_body_string(format!(
                            "echo {header:?} {body} {}",
                            decoded.join(" ")
                        ))
                    })
                    .mount(&server)
                    .await;
                let params = ExchangeParams {
                    token_endpoint: &server.uri(),
                    redirect_uri: "r",
                    client_id: "client",
                    client_auth: &auth,
                    resource: "x",
                };
                let exchange = exchange_code(&params, code, verifier, 0).await.unwrap_err();
                let mut credential = credential(server.uri(), "client", expired("old", refresh));
                credential.client_auth = auth.clone();
                let session = OAuthSession::new(credential, None, Box::new(|_| {}));
                let renewal = Arc::new(session).bearer().await.unwrap_err();
                assert!(elsewhere.received_requests().await.unwrap().is_empty());
                for error in [exchange, renewal] {
                    let error = format!("{error:#}");
                    assert!(
                        error.contains(if redirects { "307" } else { "echo" }),
                        "{error}"
                    );
                    let encoded = STANDARD.encode("client:ZQ%2F4");
                    assert!(!error.contains("ZQ"), "{error}");
                    assert!(!error.contains(&encoded), "{error}");
                }
            }
        }
    }

    /// Both token requests identify the client the way it was registered.
    #[tokio::test]
    async fn token_requests_carry_the_client_identity() {
        // `a:b` and `s/3` form-encoded, then base64.
        let basic = "Basic YSUzQWI6cyUyRjM=";
        for (auth, header, body) in [
            (ClientAuth::Public, None, "client_id=a%3Ab"),
            (
                ClientAuth::Post("s/3".into()),
                None,
                "client_id=a%3Ab&client_secret=s%2F3",
            ),
            (ClientAuth::Basic("s/3".into()), Some(basic), ""),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(wiremock::matchers::header("accept", "application/json"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": "at",
                    "expires_in": 3600,
                })))
                .mount(&server)
                .await;
            let params = ExchangeParams {
                token_endpoint: &server.uri(),
                redirect_uri: "r",
                client_id: "a:b",
                client_auth: &auth,
                resource: "x",
            };
            let request = token_request(
                &reqwest::Client::new(),
                params.token_endpoint,
                params.client_id,
                params.client_auth,
                &[],
            )
            .build()
            .unwrap();
            assert_eq!(
                request
                    .headers()
                    .get(AUTHORIZATION)
                    .map(HeaderValue::is_sensitive),
                header.map(|_| true)
            );
            exchange_code(&params, "c", "v", 0).await.unwrap();
            let mut credential = credential(server.uri(), "a:b", expired("old", "rt"));
            credential.client_auth = auth;
            credential.resource = "x".into();
            let session = OAuthSession::new(credential, None, Box::new(|_| {}));
            assert_eq!(Arc::new(session).bearer().await.unwrap(), "at");

            let requests = server.received_requests().await.unwrap();
            let sent: Vec<_> = requests
                .iter()
                .map(|request| {
                    let header = request.headers.get("authorization");
                    (
                        header.map(|value| value.to_str().unwrap()),
                        std::str::from_utf8(&request.body).unwrap(),
                    )
                })
                .collect();
            let end = |form: &str| match body {
                "" => form.to_string(),
                body => format!("{form}&{body}"),
            };
            let exchange = end(
                "grant_type=authorization_code&code=c&redirect_uri=r&code_verifier=v&resource=x",
            );
            let refresh = end("grant_type=refresh_token&refresh_token=rt&resource=x");
            assert_eq!(
                sent,
                [(header, exchange.as_str()), (header, refresh.as_str())]
            );
        }
    }

    #[tokio::test]
    async fn callback_returns_code_on_matching_state() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = reqwest::Client::new()
                .get(format!(
                    "http://127.0.0.1:{port}/callback?code=the-code&state=st"
                ))
                .send()
                .await;
        });
        let code = await_callback(
            listener,
            redirect("st"),
            Duration::from_secs(5),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(code, "the-code");
    }

    /// A wrong-state request is ignored, not fatal: the real redirect still
    /// completes the login.
    #[tokio::test]
    async fn callback_ignores_mismatched_state_and_keeps_waiting() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            let _ = client
                .get(format!(
                    "http://127.0.0.1:{port}/callback?code=c&state=WRONG"
                ))
                .send()
                .await;
            let _ = client
                .get(format!(
                    "http://127.0.0.1:{port}/callback?code=right&state=expected"
                ))
                .send()
                .await;
        });
        let code = await_callback(
            listener,
            redirect("expected"),
            Duration::from_secs(5),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(code, "right");
    }

    /// A matching authorization-server error ends the login with its message.
    #[tokio::test]
    async fn callback_surfaces_matching_error_redirect() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = reqwest::Client::new()
                .get(format!(
                    "http://127.0.0.1:{port}/callback?error=access_denied&error_description=%1B%5B2Jno&state=st"
                ))
                .send()
                .await;
        });
        let error = await_callback(
            listener,
            redirect("st"),
            Duration::from_secs(5),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "authorization server returned error 'access_denied': \u{FFFD}[2Jno"
        );
    }

    /// A connection that never sends a request line (browser pre-connect, port
    /// scan) must not consume the whole login window.
    #[tokio::test]
    async fn idle_callback_connection_does_not_block_the_real_redirect() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let idle = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = reqwest::Client::new()
                .get(format!("http://127.0.0.1:{port}/callback?code=c&state=st"))
                .send()
                .await;
        });
        let started = std::time::Instant::now();
        let code = await_callback(
            listener,
            redirect("st"),
            Duration::from_secs(5),
            Duration::from_millis(200),
        )
        .await
        .unwrap();
        assert_eq!(code, "c");
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(idle);
    }

    #[tokio::test]
    async fn callback_times_out() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let error = await_callback(
            listener,
            redirect("s"),
            Duration::from_millis(50),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out"), "got: {error}");
    }

    #[tokio::test]
    async fn token_exchange_sends_verifier_and_resource() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("code_verifier=ver"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("resource="))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-1",
                "refresh_token": "rt-1",
                "expires_in": 3600,
                "token_type": "Bearer",
            })))
            .mount(&server)
            .await;
        let token = exchange_code(
            &ExchangeParams {
                token_endpoint: &format!("{}/token", server.uri()),
                redirect_uri: "http://127.0.0.1:9/callback",
                client_id: "client-1",
                client_auth: &ClientAuth::Public,
                resource: "https://mcp.example.com/mcp",
            },
            "the-code",
            "ver",
            1000,
        )
        .await
        .unwrap();
        assert_eq!(token.access_token, "at-1");
        assert_eq!(token.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(token.expires_at, Some(4600));
    }

    /// Build a session whose token is already expired, so `bearer()` refreshes
    /// proactively; assert the new token is returned and persisted.
    #[tokio::test]
    async fn session_refreshes_expired_token_and_persists() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=rt-old"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-new",
                "expires_in": 3600,
            })))
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let bearer = session.bearer().await.unwrap();
        assert_eq!(bearer, "at-new");
        // Refresh with no rotated refresh_token keeps the old one.
        let persisted = store.stored().unwrap();
        assert_eq!(persisted.token.access_token, "at-new");
        assert_eq!(persisted.token.refresh_token.as_deref(), Some("rt-old"));
        assert!(!session.needs_relogin());
    }

    #[tokio::test]
    async fn session_refresh_failure_marks_relogin() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": "invalid_grant",
            })))
            .mount(&server)
            .await;
        let session = test_session(
            format!("{}/token", server.uri()),
            expired("at-old", "rt-bad"),
            None,
        );
        let err = session.bearer().await.unwrap_err();
        assert!(err.to_string().contains("invalid_grant"), "got: {err}");
        assert!(session.needs_relogin());
    }

    #[tokio::test]
    async fn oversized_refresh_error_keeps_the_credential() {
        let server = MockServer::start().await;
        let body = format!(
            r#"{{"error":"invalid_grant","detail":"{}"}}"#,
            "x".repeat(64 * 1024)
        );
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(400).set_body_string(body))
            .mount(&server)
            .await;
        let session = test_session(
            format!("{}/token", server.uri()),
            expired("at-old", "rt-bad"),
            None,
        );

        let error = session.bearer().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "token refresh failed: 400 Bad Request; will retry on the next request"
        );
        assert!(!session.needs_relogin());
    }

    #[test]
    fn only_complete_terminal_rejections_are_definitive() {
        let grant = r#"{"error":"invalid_grant"}"#;
        for (status, text, truncated, definitive) in [
            (400, grant, false, true),
            (401, r#"{"error":"invalid_client"}"#, false, true),
            (400, r#"{"error":"unauthorized_client"}"#, false, true),
            (503, grant, false, false),
            (429, grant, false, false),
            (500, grant, false, false),
            (400, "not json", false, false),
            (401, "", false, false),
            (400, r#"{"error":"temporarily_unavailable"}"#, false, false),
            (
                400,
                r#"{"diagnostics":{"error":"invalid_grant"}}"#,
                false,
                false,
            ),
            (400, r#"{"error":null}"#, false, false),
            (400, grant, true, false),
            (
                400,
                r#"{"error":"invalid_grant","detail":"cut"#,
                true,
                false,
            ),
            (
                400,
                r#"{"error"::"invalid_grant","detail":"cut"#,
                true,
                false,
            ),
        ] {
            let body = ErrorBody::from_bytes(text.as_bytes(), truncated);
            assert_eq!(
                refresh_failure_is_definitive(status, &body),
                definitive,
                "{status} {text:?}, truncated={truncated}"
            );
        }
    }

    /// A stalled token endpoint must not pin the refresh: the request fails on
    /// its own deadline, and the failure stays transient (no relogin verdict).
    #[tokio::test]
    async fn unresponsive_token_endpoint_fails_the_refresh_on_its_deadline() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let session = Arc::new(OAuthSession::with_client(
            http,
            OAuthCredential {
                client_auth: Default::default(),
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                token: expired("at-old", "rt-1"),
                resource: "https://mcp.example.com/mcp".into(),
            },
            None,
            Box::new(|_| {}),
        ));
        let started = std::time::Instant::now();
        let error = tokio::time::timeout(Duration::from_secs(2), session.bearer())
            .await
            .expect("refresh must fail on its own deadline, not hang")
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("token refresh request failed"),
            "{error:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(!session.needs_relogin());
    }

    /// A 5xx from the token endpoint is not an authentication verdict; a later
    /// successful refresh clears an earlier relogin flag.
    #[tokio::test]
    async fn transient_refresh_failure_keeps_credential_and_success_clears_relogin() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"access_token": "at-new"})),
            )
            .with_priority(2)
            .mount(&server)
            .await;
        let session = test_session(
            format!("{}/token", server.uri()),
            expired("at-old", "rt-1"),
            None,
        );
        let error = session.bearer().await.unwrap_err();
        assert!(error.to_string().contains("503"), "got: {error}");
        assert!(!session.needs_relogin());

        session.mark_relogin_required();
        assert_eq!(session.bearer().await.unwrap(), "at-new");
        assert!(!session.needs_relogin());
    }

    /// A token endpoint that accepts a request and holds the response until the
    /// test releases it, so a login can land while the refresh is in flight.
    async fn held_token_endpoint(
        status_line: &'static str,
        body: &'static str,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 8192];
            let _ = stream.read(&mut request).await;
            let _ = started_tx.send(());
            let _ = release_rx.await;
            let response = format!(
                "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        (endpoint, started_rx, release_tx)
    }

    async fn wait_started(
        started: tokio::sync::oneshot::Receiver<()>,
        caller: &mut tokio::task::JoinHandle<Result<String>>,
    ) {
        tokio::select! {
            result = started => result.expect("held token endpoint exited before receiving a request"),
            outcome = &mut *caller => panic!("caller finished before reaching token endpoint: {outcome:?}"),
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("timed out waiting for token endpoint request"),
        }
    }

    /// Cancelling the caller (Esc, a request deadline) must not cancel the
    /// refresh: the provider already rotated the token, so the write has to run.
    #[tokio::test]
    async fn a_cancelled_caller_does_not_lose_the_rotated_token() {
        let (endpoint, started, release) = held_token_endpoint(
            "200 OK",
            r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#,
        )
        .await;
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;
        caller.abort();
        let _ = caller.await;

        let wait = session.wait_for_refreshes(Duration::from_secs(2));
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
        release.send(()).unwrap();
        wait.await;

        let stored = store.stored().expect("rotated token must be persisted");
        assert_eq!(stored.token.access_token, "at-new");
        assert_eq!(stored.token.refresh_token.as_deref(), Some("rt-new"));
    }

    /// Two sessions racing on one credential serialize behind the
    /// cross-process lock: only the first hits the token endpoint, and the
    /// second adopts its persisted result.
    #[tokio::test]
    async fn concurrent_sessions_share_one_refresh_behind_the_lock() {
        let (endpoint, started, release) = held_token_endpoint(
            "200 OK",
            r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#,
        )
        .await;
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let first = test_session(
            endpoint.clone(),
            expired("at-old", "rt-old"),
            Some(store.clone()),
        );
        let second = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let mut first_call = tokio::spawn({
            let first = Arc::clone(&first);
            async move { first.bearer().await }
        });
        wait_started(started, &mut first_call).await;

        let second_waiting = store.notify_next_waiter();
        let second_call = tokio::spawn({
            let second = Arc::clone(&second);
            async move { second.bearer().await }
        });
        second_waiting.await.unwrap();
        release.send(()).unwrap();

        assert_eq!(first_call.await.unwrap().unwrap(), "at-new");
        assert_eq!(second_call.await.unwrap().unwrap(), "at-new");
        assert_eq!(store.write_count(), 1);
    }

    /// A login that lands while the refresh request is in flight wins: the
    /// session adopts its full credential and never overwrites it.
    #[tokio::test]
    async fn a_login_during_a_refresh_is_not_overwritten() {
        let (endpoint, started, release) = held_token_endpoint(
            "200 OK",
            r#"{"access_token":"at-refreshed","refresh_token":"rt-refreshed","expires_in":3600}"#,
        )
        .await;
        let login = credential(
            "https://new-as.example.com/token",
            "client-login",
            fresh("at-login", "rt-login"),
        );
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;
        store.set_credential(Some(login.clone()));
        release.send(()).unwrap();

        assert_eq!(caller.await.unwrap().unwrap(), "at-login");
        assert_eq!(store.stored(), Some(login));
        assert!(!session.needs_relogin());
    }

    /// Adopting a fresh login must also replace `client_id` and
    /// `token_endpoint`: DCR assigns a new client_id per login and an AS
    /// migration changes the endpoint, so the next refresh must never send the
    /// new refresh token to the old endpoint or with the old client_id.
    #[tokio::test]
    async fn adopting_a_new_login_uses_all_of_it_on_the_next_refresh() {
        let old_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&old_server)
            .await;

        let new_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/new-token"))
            .and(body_string_contains("client_id=client-new"))
            .and(body_string_contains("client_secret=s3"))
            .and(body_string_contains("resource=new-audience"))
            .and(body_string_contains("refresh_token=rt-login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-after-login",
                "refresh_token": "rt-after-login",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&new_server)
            .await;

        let old_endpoint = format!("{}/token", old_server.uri());
        let new_endpoint = format!("{}/new-token", new_server.uri());
        let store = MemoryStore::new(Some(credential(
            &old_endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(
            old_endpoint,
            expired("at-old", "rt-old"),
            Some(store.clone()),
        );
        // Simulate a fresh login where everything but the server URL changed.
        let mut login = credential(&new_endpoint, "client-new", fresh("at-login", "rt-login"));
        login.client_auth = ClientAuth::Post("s3".into());
        login.resource = "new-audience".into();
        store.set_credential(Some(login.clone()));

        assert_eq!(session.bearer().await.unwrap(), "at-login");
        // Next refresh (e.g. after 401) must hit the new endpoint and client_id.
        assert_eq!(
            session.refresh_after_401("at-login").await.unwrap(),
            RefreshOutcome::Refreshed
        );
        assert_eq!(session.bearer().await.unwrap(), "at-after-login");
        // And what it stores can be refreshed the same way again.
        let stored = store.stored().unwrap();
        login.token = OAuthToken {
            expires_at: stored.token.expires_at,
            ..expired("at-after-login", "rt-after-login")
        };
        assert_eq!(stored, login);
        old_server.verify().await;
        new_server.verify().await;
    }

    /// A definitive rejection is rechecked against the store: a login that
    /// finished meanwhile means "logged in", not "log in again".
    #[tokio::test]
    async fn a_rejected_refresh_adopts_a_login_that_landed_meanwhile() {
        let (endpoint, started, release) =
            held_token_endpoint("400 Bad Request", r#"{"error":"invalid_grant"}"#).await;
        let login = credential(&endpoint, "client-login", fresh("at-login", "rt-login"));
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;
        store.set_credential(Some(login.clone()));
        release.send(()).unwrap();

        assert_eq!(caller.await.unwrap().unwrap(), "at-login");
        assert_eq!(store.stored(), Some(login));
        assert!(!session.needs_relogin());
    }

    /// A store read error during the post-rejection recheck must not mask the
    /// authorization server's definitive rejection or skip `needs_relogin`.
    #[tokio::test]
    async fn a_store_read_error_after_definitive_rejection_still_marks_relogin() {
        let (endpoint, started, release) =
            held_token_endpoint("400 Bad Request", r#"{"error":"invalid_grant"}"#).await;
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let session = Arc::new(OAuthSession::new(
            OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: expired("at-old", "rt-old"),
                resource: "https://mcp.example.com/mcp".into(),
            },
            Some(Arc::new(store.clone())),
            Box::new(move |message| sink.lock().unwrap().push(message.to_string())),
        ));
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;
        store.set_fail_reads(true);
        release.send(()).unwrap();

        let error = caller.await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("invalid_grant"), "{error:#}");
        assert!(session.needs_relogin());
        let warnings = warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("re-check stored OAuth credential"),
            "{warnings:?}"
        );
    }

    /// A logout before refresh must not be undone.
    #[tokio::test]
    async fn a_removed_credential_is_not_revived() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "at-new", "expires_in": 3600})),
            )
            .expect(0)
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        store.set_credential(None);

        let error = session.bearer().await.unwrap_err();
        assert!(format!("{error:#}").contains("removed"), "{error:#}");
        assert!(session.needs_relogin());
        assert!(store.stored().is_none());
        server.verify().await;
    }

    /// A logout while a refresh is already in flight must also stay removed
    /// when the response comes back.
    #[tokio::test]
    async fn a_credential_removed_mid_refresh_is_not_revived() {
        let (endpoint, started, release) = held_token_endpoint(
            "200 OK",
            r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#,
        )
        .await;
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;
        store.set_credential(None);
        release.send(()).unwrap();

        let error = caller.await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("removed"), "{error:#}");
        assert!(session.needs_relogin());
        assert!(store.stored().is_none());
    }

    /// Adopting a stored credential that is itself already expired refreshes
    /// from that newer credential right away instead of handing out a stale
    /// bearer.
    #[tokio::test]
    async fn adopting_an_already_expired_stored_credential_refreshes_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("refresh_token=rt-peer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-fresh",
                "refresh_token": "rt-fresh",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-peer", "rt-peer"),
        )));
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));

        assert_eq!(session.bearer().await.unwrap(), "at-fresh");
        let stored = store.stored().unwrap();
        assert_eq!(stored.token.access_token, "at-fresh");
        assert_eq!(stored.token.refresh_token.as_deref(), Some("rt-fresh"));
        server.verify().await;
    }

    /// Proactive expiry refresh only needs a non-expiring stored credential:
    /// if a peer or fresh login extended `expires_at` on the same access token
    /// (even without a `refresh_token`), `bearer()` adopts it without hitting
    /// the token endpoint or marking relogin.
    #[tokio::test]
    async fn proactive_refresh_adopts_same_access_token_with_extended_expiry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let extended = OAuthToken {
            access_token: "at-same".into(),
            refresh_token: None,
            expires_at: Some(now_unix() + 3600),
            scope: None,
        };
        let store = MemoryStore::new(Some(credential(&endpoint, "client-1", extended.clone())));
        let session = test_session(endpoint, expired("at-same", "rt-old"), Some(store.clone()));

        assert_eq!(session.bearer().await.unwrap(), "at-same");
        assert!(!session.needs_relogin());
        assert_eq!(store.stored().unwrap().token, extended);
        server.verify().await;
    }

    /// On the 401 path, adopting a stored credential that carries the exact
    /// same bearer the resource server just rejected is not enough even when
    /// its `expires_at` is in the future: keep the lock and refresh it.
    #[tokio::test]
    async fn reactive_401_refreshes_when_stored_credential_has_same_rejected_bearer() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("refresh_token=rt-peer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-new",
                "refresh_token": "rt-new",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            fresh("at-rejected", "rt-peer"),
        )));
        let session = test_session(
            endpoint,
            fresh("at-rejected", "rt-old"),
            Some(store.clone()),
        );

        assert_eq!(
            session.refresh_after_401("at-rejected").await.unwrap(),
            RefreshOutcome::Refreshed
        );
        assert_eq!(session.bearer().await.unwrap(), "at-new");
        server.verify().await;
    }

    /// A failed write keeps the rotated refresh token in memory without
    /// advancing the disk baseline: the next refresh must keep using the live
    /// rotated token rather than rolling back to the stale on-disk entry, and
    /// persists once the store recovers.
    #[tokio::test]
    async fn a_failed_write_keeps_the_rotated_token_across_the_next_refresh() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("refresh_token=rt-old"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-mem",
                "refresh_token": "rt-mem",
                "expires_in": 0,
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("refresh_token=rt-mem"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-recovered",
                "refresh_token": "rt-recovered",
                "expires_in": 3600,
            })))
            .expect(1)
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let store = MemoryStore::failing_writes(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        ));
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&warnings);
        let session = Arc::new(OAuthSession::new(
            OAuthCredential {
                credential_id: "cred-test".into(),
                token_endpoint: endpoint,
                client_id: "client-1".into(),
                client_auth: Default::default(),
                token: expired("at-old", "rt-old"),
                resource: "https://mcp.example.com/mcp".into(),
            },
            Some(Arc::new(store.clone())),
            Box::new(move |message| sink.lock().unwrap().push(message.to_string())),
        ));

        assert_eq!(session.bearer().await.unwrap(), "at-mem");
        assert_eq!(store.stored().unwrap().token.access_token, "at-old");
        assert!(!session.needs_relogin());
        {
            let warnings = warnings.lock().unwrap();
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            assert!(
                warnings[0].contains("could not persist refreshed OAuth token"),
                "{warnings:?}"
            );
        }

        // Disk recovers: the next refresh must use `rt-mem` (not roll back to
        // the stale on-disk `at-old`/`rt-old`) and CAS against the old baseline.
        store.set_fail_writes(false);
        assert_eq!(session.bearer().await.unwrap(), "at-recovered");
        let stored = store.stored().unwrap();
        assert_eq!(stored.token.access_token, "at-recovered");
        assert_eq!(stored.token.refresh_token.as_deref(), Some("rt-recovered"));
        server.verify().await;
    }

    /// Once shutdown begins, a refresh still queued for the cross-process lock
    /// must not start a new token-endpoint POST when the lock is released: a
    /// rotation fired right before the shutdown deadline could not be persisted.
    #[tokio::test]
    async fn shutdown_stops_a_queued_refresh_from_starting_a_new_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let endpoint = format!("{}/token", server.uri());
        let store = MemoryStore::new(Some(credential(
            &endpoint,
            "client-1",
            expired("at-old", "rt-old"),
        )));
        // Hold the cross-process lock to simulate another process refreshing.
        let peer_lock = store.lock_for_refresh().unwrap();
        let queued = store.notify_next_waiter();
        let session = test_session(endpoint, expired("at-old", "rt-old"), Some(store.clone()));
        let caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        queued.await.unwrap();

        let wait = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.wait_for_refreshes(Duration::from_secs(2)).await }
        });
        // Give `wait_for_refreshes` a turn to set `shutting_down` before the
        // peer releases the lock with the stored credential still unchanged.
        while !session.shutting_down.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        drop(peer_lock);

        wait.await.unwrap();
        assert!(caller.await.unwrap().is_err());
        server.verify().await;
    }

    /// Full login over a mock AS: discovery + DCR + token exchange, with the
    /// `open_url` hook driving the loopback callback (as a browser would).
    /// `answer` is the redirect's query besides `state`, `{base}` being the
    /// issuer. Returns the outcome and how often a token was asked for.
    async fn mock_login(iss_supported: bool, answer: &str) -> (Result<LoginOutcome>, usize) {
        let server = MockServer::start().await;
        let base = server.uri();
        Mock::given(method("GET"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(401).insert_header(
                    "www-authenticate",
                    format!(
                        "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
                    )
                    .as_str(),
                ),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-protected-resource"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "resource": base.clone(),
                "authorization_servers": [base.clone()],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": base.clone(),
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"],
                "registration_endpoint": format!("{base}/register"),
                "authorization_response_iss_parameter_supported": iss_supported,
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/register"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"client_id": "dcr-42"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("client_id=dcr-42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "at-final",
                "refresh_token": "rt-final",
                "expires_in": 3600,
            })))
            .mount(&server)
            .await;

        // The "browser": parse the port from the authorize URL's redirect_uri
        // and hit the loopback callback with the matching state.
        let answer = answer.replace("{base}", &base);
        let open = |authorize_url: &str| -> Result<()> {
            let url = Url::parse(authorize_url).unwrap();
            let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
            let redirect = Url::parse(&q["redirect_uri"]).unwrap();
            let port = redirect.port().unwrap();
            let state = q["state"].clone();
            tokio::spawn(async move {
                let _ = reqwest::Client::new()
                    .get(format!(
                        "http://127.0.0.1:{port}/callback?{answer}&state={state}"
                    ))
                    .send()
                    .await;
            });
            Ok(())
        };
        let outcome = login(&format!("{base}/mcp"), None, &[], open).await;
        if let Ok(outcome) = &outcome {
            assert_eq!(outcome.client_id, "dcr-42");
            assert_eq!(outcome.token.access_token, "at-final");
            assert_eq!(outcome.token.refresh_token.as_deref(), Some("rt-final"));
            assert_eq!(outcome.token_endpoint, format!("{base}/token"));
            // What the metadata calls the server, not the URL asked.
            assert_eq!(outcome.resource, base);
        }
        let exchanges = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == "/token")
            .count();
        (outcome, exchanges)
    }

    #[tokio::test]
    async fn login_end_to_end_via_mock_server() {
        for (iss_supported, answer) in [
            (false, "code=auth-code"),
            (false, "code=auth-code&iss={base}"),
            (true, "code=auth-code&iss={base}"),
        ] {
            let (outcome, exchanges) = mock_login(iss_supported, answer).await;
            outcome.unwrap();
            assert_eq!(exchanges, 1);
        }
    }

    /// RFC 9207: the code of another server never reaches the token endpoint,
    /// and neither does its error text reach the user.
    #[tokio::test]
    async fn a_redirect_from_another_issuer_ends_the_login_before_the_exchange() {
        for (iss_supported, answer) in [
            (true, "code=auth-code"),
            (true, "code=auth-code&iss=https://other.example"),
            (false, "code=auth-code&iss=https://other.example"),
            (false, "code=auth-code&iss={base}/"),
            (false, "code=auth-code&iss="),
            (true, "code=auth-code&iss=https://other.example&iss={base}"),
            (true, "error=access_denied&error_description=call-us"),
            (
                false,
                "error=access_denied&error_description=call-us&iss=https://other.example",
            ),
        ] {
            let (outcome, exchanges) = mock_login(iss_supported, answer).await;
            let error = format!("{:#}", outcome.unwrap_err());
            let expected = if answer.matches("iss=").count() > 1 {
                "repeats a parameter"
            } else {
                "does not name"
            };
            assert!(error.contains(expected), "{answer}: {error}");
            assert!(
                !error.contains("denied") && !error.contains("call-us"),
                "{error}"
            );
            assert_eq!(exchanges, 0, "{answer}");
        }
    }

    /// A stray loopback connection that fails while reading is not the browser
    /// and must not end the login.
    #[tokio::test]
    async fn a_connection_that_resets_is_ignored() {
        struct ResetStream;
        impl tokio::io::AsyncRead for ResetStream {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::from(
                    std::io::ErrorKind::ConnectionReset,
                )))
            }
        }
        impl tokio::io::AsyncWrite for ResetStream {
            fn poll_write(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                buf: &[u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                std::task::Poll::Ready(Ok(buf.len()))
            }
            fn poll_flush(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
            fn poll_shutdown(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
        }

        let mut stream = ResetStream;
        assert_eq!(
            handle_callback_connection(&mut stream, redirect("state"))
                .await
                .unwrap(),
            None
        );
    }

    #[test]
    fn only_peer_level_accept_errors_are_retried() {
        for kind in [
            std::io::ErrorKind::ConnectionAborted,
            std::io::ErrorKind::ConnectionReset,
            std::io::ErrorKind::Interrupted,
        ] {
            assert!(
                transient_accept_error(&std::io::Error::from(kind)),
                "{kind:?}"
            );
        }
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::InvalidInput,
        ] {
            assert!(
                !transient_accept_error(&std::io::Error::from(kind)),
                "{kind:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_accept_error_is_retried_before_a_connection_arrives() {
        let mut attempts = std::collections::VecDeque::from([
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
            Err(std::io::Error::from(std::io::ErrorKind::Interrupted)),
            Ok(()),
        ]);
        let accepted: () = next_callback_connection(|| {
            std::future::ready(attempts.pop_front().expect("an attempt"))
        })
        .await
        .unwrap();
        assert_eq!(accepted, ());
    }

    #[tokio::test]
    async fn a_terminal_accept_error_ends_the_wait() {
        let mut attempts: std::collections::VecDeque<std::io::Result<()>> =
            std::collections::VecDeque::from([Err(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied,
            ))]);
        assert!(
            next_callback_connection(|| {
                std::future::ready(attempts.pop_front().expect("an attempt"))
            })
            .await
            .is_err()
        );
    }
}
