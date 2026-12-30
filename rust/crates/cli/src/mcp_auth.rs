//! MCP remote OAuth, CLI side (plan 34b): the on-disk token store, the
//! `kloop mcp login <name>` flow (drive [`kloop_mcp::oauth::login`], open the
//! browser, persist), and building an [`OAuthSession`] from a stored token for
//! connect time. The wire protocol (PKCE/discovery/token exchange/refresh) lives
//! in `kloop-mcp`; this module owns everything with a config-file or terminal
//! side-effect, so reqwest never enters the CLI.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;

use kloop_mcp::oauth::ClientAuth;
use kloop_mcp::oauth::LoginOutcome;
use kloop_mcp::oauth::OAuthCredential;
use kloop_mcp::oauth::OAuthSession;
use kloop_mcp::oauth::RefreshLock;
use kloop_mcp::oauth::StoreResult;
use kloop_mcp::oauth::TokenStore;
use kloop_mcp::oauth::login;
use url::Url;

use crate::mcp::McpTransport;
use crate::mcp::load_mcp_servers;
use crate::user_config::UserConfig;

const OAUTH_STORE_LABEL: &str = "~/.kloop/mcp-oauth.json";

/// One stored credential. `resource` is the RFC 8707 audience the refresh binds
/// to, which need not be the server URL the store key is derived from; the token
/// fields flatten in so the JSON is one flat object per server.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct StoredCredential {
    client_id: String,
    #[serde(default, skip_serializing_if = "ClientAuth::is_public")]
    client_auth: ClientAuth,
    token_endpoint: String,
    resource: String,
    /// Stable per-login identity, preserved by refreshes and changed by a
    /// fresh login. Sent to the session so cancellation can stay within one
    /// account.
    credential_id: String,
    #[serde(flatten)]
    token: kloop_mcp::oauth::OAuthToken,
}

impl StoredCredential {
    fn oauth_credential(&self) -> OAuthCredential {
        OAuthCredential {
            resource: self.resource.clone(),
            client_auth: self.client_auth.clone(),
            token_endpoint: self.token_endpoint.clone(),
            client_id: self.client_id.clone(),
            token: self.token.clone(),
            credential_id: self.credential_id.clone(),
        }
    }

    fn apply_oauth_credential(&mut self, credential: &OAuthCredential) {
        self.token_endpoint = credential.token_endpoint.clone();
        self.client_id = credential.client_id.clone();
        self.client_auth = credential.client_auth.clone();
        self.resource = credential.resource.clone();
        self.token = credential.token.clone();
        self.credential_id = credential.credential_id.clone();
    }
}

/// The whole file: a version tag plus credentials keyed by `name|hash(url)`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    credentials: BTreeMap<String, StoredCredential>,
}

/// Where a background OAuth warning goes. The TUI installs its transcript
/// channel (stderr would fight the viewport); every other front-end keeps
/// [`crate::eprint_note`].
#[derive(Clone, Default)]
pub struct NoteSink {
    sink: Arc<Mutex<Option<kloop_tui::NoteFn>>>,
}

/// Restores [`NoteSink`] to the stderr fallback when the owning front-end
/// exits, so warnings emitted during post-UI shutdown (e.g. an in-flight OAuth
/// refresh that fails to write) are not lost into a closed TUI channel.
pub struct NoteSinkReset {
    sink: NoteSink,
}

impl Drop for NoteSinkReset {
    fn drop(&mut self) {
        *self.sink.sink.lock().unwrap() = None;
    }
}

impl NoteSink {
    pub fn install(&self, note: kloop_tui::NoteFn) {
        *self.sink.lock().unwrap() = Some(note);
    }

    #[must_use]
    pub fn reset_on_drop(&self) -> NoteSinkReset {
        NoteSinkReset { sink: self.clone() }
    }

    fn emit(&self, message: &str) {
        let sink = self.sink.lock().unwrap().clone();
        match sink {
            Some(note) => note(message),
            None => crate::eprint_note(message),
        }
    }
}

/// Read/modify/write access to the token file. Cheap (just holds the path); each
/// operation locks and re-reads the shared store before replacing it.
#[derive(Clone)]
pub struct CredentialStore {
    path: PathBuf,
    notes: NoteSink,
}

impl CredentialStore {
    pub fn new(path: PathBuf) -> Self {
        CredentialStore {
            path,
            notes: NoteSink::default(),
        }
    }

    pub(crate) fn with_notes(path: PathBuf, notes: NoteSink) -> Self {
        CredentialStore { path, notes }
    }

    pub fn default_path() -> Result<Self> {
        Ok(CredentialStore::new(crate::user_config::oauth_store_path()?))
    }

    fn read(&self) -> Result<StoreFile> {
        match crate::private_store::read_private_string(&self.path, OAUTH_STORE_LABEL)? {
            Some(raw) => serde_json::from_str(&raw).context("cannot parse the OAuth store"),
            None => Ok(StoreFile::default()),
        }
    }

    /// Read for a replacing write. A file that no longer parses (including one
    /// from before `credential_id` existed) has no usable entries left, so a
    /// fresh login replaces it instead of failing. When the outer shape still
    /// parses but one entry does not, only that entry is dropped: another
    /// server's recoverable credential must not be erased by this login.
    fn read_for_save(&self) -> Result<StoreFile> {
        match crate::private_store::read_private_string(&self.path, OAUTH_STORE_LABEL)? {
            Some(raw) => Ok(self.salvage_store(&raw)),
            None => Ok(StoreFile::default()),
        }
    }

    fn salvage_store(&self, raw: &str) -> StoreFile {
        if let Ok(file) = serde_json::from_str::<StoreFile>(raw) {
            return file;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
            self.notes.emit(&format!(
                "{OAUTH_STORE_LABEL} could not be parsed; replacing it with this login"
            ));
            return StoreFile::default();
        };
        let Some(entries) = value.get("credentials").and_then(|value| value.as_object()) else {
            self.notes.emit(&format!(
                "{OAUTH_STORE_LABEL} has no credential map; replacing it with this login"
            ));
            return StoreFile::default();
        };
        let mut file = StoreFile {
            version: value
                .get("version")
                .and_then(|value| value.as_u64())
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(0),
            credentials: BTreeMap::new(),
        };
        let mut dropped = 0usize;
        for (key, entry) in entries {
            match serde_json::from_value::<StoredCredential>(entry.clone()) {
                Ok(credential) => {
                    file.credentials.insert(key.clone(), credential);
                }
                Err(_) => dropped += 1,
            }
        }
        if dropped > 0 {
            self.notes.emit(&format!(
                "{OAUTH_STORE_LABEL}: ignored {dropped} unreadable credential {}; \
                 this login will rewrite the file",
                kloop_protocol::plural_noun(dropped, "entry", "entries")
            ));
        }
        file
    }

    fn write(&self, file: &StoreFile) -> Result<()> {
        let json = serde_json::to_string_pretty(file)?;
        crate::private_store::write_private_atomic(&self.path, OAUTH_STORE_LABEL, json.as_bytes())
    }

    fn open_lock(&self, name: &OsStr) -> Result<crate::private_store::ExclusiveFileLock> {
        let parent = self
            .path
            .parent()
            .context("OAuth store has no parent directory")?;
        let dir = crate::private_store::PrivateDir::ensure(parent, &[], OAUTH_STORE_LABEL)?;
        dir.open_lock(name, OAUTH_STORE_LABEL)
    }

    /// The short-lived lock that serializes read-modify-write on the whole
    /// file. A login and a refresh both take it, but neither holds it across
    /// the token-endpoint request ([`CredentialStore::refresh_lock`] does).
    fn lock(&self) -> Result<crate::private_store::ExclusiveFileLock> {
        let lock_path = self.path.with_extension("lock");
        let name = lock_path
            .file_name()
            .context("OAuth store has no lock file name")?;
        self.open_lock(name)
    }

    /// The per-credential lock held for a whole refresh transaction, so two
    /// processes never replay the same rotating refresh token.
    fn refresh_lock(&self, key: &str) -> Result<crate::private_store::ExclusiveFileLock> {
        let digest = Sha256::digest(key.as_bytes());
        let head: [u8; 8] = digest[..8]
            .try_into()
            .expect("SHA-256 has at least 8 bytes");
        let name = format!(
            "mcp-oauth-refresh-{}.lock",
            kloop_protocol::hex_lower(&head)
        );
        self.open_lock(OsStr::new(&name))
    }

    /// Persist a fresh login, replacing any prior credential for this server.
    fn save(&self, name: &str, url: &str, outcome: LoginOutcome) -> Result<()> {
        let _lock = self.lock()?;
        let mut file = self.read_for_save()?;
        file.version = 1;
        file.credentials.insert(
            credential_key(name, url),
            StoredCredential {
                client_auth: outcome.client_auth,
                client_id: outcome.client_id,
                token_endpoint: outcome.token_endpoint,
                resource: outcome.resource,
                token: outcome.token,
                credential_id: outcome.credential_id,
            },
        );
        self.write(&file)
    }

    fn get(&self, name: &str, url: &str) -> Result<Option<StoredCredential>> {
        Ok(self.read()?.credentials.remove(&credential_key(name, url)))
    }

    /// Build a request-time [`OAuthSession`] for a logged-in server, or `None`
    /// if there's no stored token. Refreshes take the per-credential lock and
    /// write through [`RefreshStore`].
    pub fn session_for(
        self: &Arc<Self>,
        name: &str,
        url: &str,
    ) -> Result<Option<Arc<OAuthSession>>> {
        let Some(cred) = self.get(name, url)? else {
            return Ok(None);
        };
        let store = Arc::new(RefreshStore {
            store: (**self).clone(),
            key: credential_key(name, url),
        });
        let notes = self.notes.clone();
        let warn = Box::new(move |message: &str| {
            notes.emit(&kloop_core::event::warning_note(message));
        });
        Ok(Some(Arc::new(OAuthSession::new(
            cred.oauth_credential(),
            Some(store),
            warn,
        ))))
    }
}

/// One credential's refresh lock plus conditional reads/writes of its token.
struct RefreshStore {
    store: CredentialStore,
    key: String,
}

impl TokenStore for RefreshStore {
    fn lock_for_refresh(&self) -> Result<Box<dyn RefreshLock>> {
        Ok(Box::new(StoreRefreshLock {
            store: self.store.clone(),
            key: self.key.clone(),
            _lock: self.store.refresh_lock(&self.key)?,
        }))
    }
}

struct StoreRefreshLock {
    store: CredentialStore,
    key: String,
    _lock: crate::private_store::ExclusiveFileLock,
}

impl RefreshLock for StoreRefreshLock {
    fn load(&self) -> Result<Option<OAuthCredential>> {
        let _lock = self.store.lock()?;
        Ok(self
            .store
            .read()?
            .credentials
            .remove(&self.key)
            .map(|credential| credential.oauth_credential()))
    }

    fn store(&self, expected: &OAuthCredential, new: &OAuthCredential) -> Result<StoreResult> {
        let _lock = self.store.lock()?;
        let mut file = self.store.read()?;
        let Some(credential) = file.credentials.get_mut(&self.key) else {
            return Ok(StoreResult::Removed);
        };
        let current = credential.oauth_credential();
        if current != *expected {
            return Ok(StoreResult::Replaced(Box::new(current)));
        }
        credential.apply_oauth_credential(new);
        self.store.write(&file)?;
        Ok(StoreResult::Stored)
    }
}

/// `name|<16 hex of sha256(url)>` — including the URL hash so re-pointing a
/// server's URL leaves its old token unreachable (audience changed), matching
/// both references.
fn credential_key(name: &str, url: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    let head: [u8; 8] = digest[..8]
        .try_into()
        .expect("SHA-256 has at least 8 bytes");
    format!("{name}|{}", kloop_protocol::hex_lower(&head))
}

/// `kloop mcp login <name>`: resolve the server's OAuth config, run the
/// interactive flow (browser + loopback callback), and persist the token.
pub async fn run_login(server_name: &str) -> Result<()> {
    let config = UserConfig::load(/*mock_mode=*/ false)?;
    let servers = load_mcp_servers(config.table())?;
    let server = servers
        .iter()
        .find(|server| server.name == server_name)
        .with_context(|| format!("no [mcp.servers.{server_name}] in ~/.kloop/config.toml"))?;
    let (url, client_id, scopes) = match &server.transport {
        McpTransport::Http {
            url,
            bearer_token,
            oauth_client_id,
            oauth_scopes,
            ..
        } => {
            if bearer_token.is_some() {
                bail!(
                    "server '{server_name}' uses a static bearer_token, not OAuth; \
                     no login needed"
                );
            }
            (url.clone(), oauth_client_id.clone(), oauth_scopes.clone())
        }
        McpTransport::Stdio { .. } => {
            bail!(
                "server '{server_name}' is a stdio (local) server; OAuth applies to remote (url) servers"
            )
        }
    };

    println!("Logging in to MCP server '{server_name}' ({url})…");
    let outcome = login(&url, client_id.as_deref(), &scopes, |authorize_url| {
        println!("\nAuthorize kloop in your browser:\n\n  {authorize_url}\n");
        open_browser(authorize_url);
        println!("Waiting for the authorization redirect…");
        Ok(())
    })
    .await?;

    let store = CredentialStore::default_path()?;
    store.save(server_name, &url, outcome)?;
    println!("\n✓ Logged in to '{server_name}'. Token saved to {OAUTH_STORE_LABEL}.");
    Ok(())
}

/// Best-effort browser open. The URL is always printed too, so a failure here
/// (headless box, no handler) is harmless — the user pastes it.
fn open_browser(url: &str) {
    let Some((program, args)) = browser_command(current_browser_platform(), url) else {
        return;
    };
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _ = kloop_process_spawn::spawn_std(&mut command);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowserPlatform {
    MacOs,
    Windows,
    Other,
}

fn current_browser_platform() -> BrowserPlatform {
    if cfg!(target_os = "macos") {
        BrowserPlatform::MacOs
    } else if cfg!(target_os = "windows") {
        BrowserPlatform::Windows
    } else {
        BrowserPlatform::Other
    }
}

/// The handler command for one platform, or `None` when the URL must not reach
/// the OS at all: discovery already rejects non-web OAuth endpoints, and this
/// second check keeps a future caller from handing the system opener a `file:`
/// or app scheme. The opener receives the parsed URL, not the raw input —
/// `Url::parse` trims whitespace and rewrites special-scheme backslashes, so
/// handing over the original string would validate one URL and open another.
///
/// Windows must not go through `cmd`: the authorization URL joins its query
/// with `&`, which `Command` neither quotes nor escapes, so `cmd /C start`
/// hands the browser a truncated URL and runs the rest as commands. `rundll32`
/// receives the whole URL as one argv element and no shell parses it.
fn browser_command(platform: BrowserPlatform, url: &str) -> Option<(&'static str, Vec<String>)> {
    let url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let url = url.to_string();
    Some(match platform {
        BrowserPlatform::MacOs => ("open", vec![url]),
        BrowserPlatform::Windows => (
            "rundll32",
            vec!["url.dll,FileProtocolHandler".to_string(), url],
        ),
        BrowserPlatform::Other => ("xdg-open", vec![url]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kloop_mcp::oauth::OAuthToken;

    /// The authorization URL's query is joined with `&`; on Windows the URL
    /// must reach the protocol handler as one argv element, with no `cmd`
    /// in between to split it.
    #[test]
    fn windows_browser_command_keeps_the_whole_authorize_url_as_one_argument() {
        let url = "https://as.example.com/authorize?response_type=code&client_id=c\
                   &redirect_uri=http%3A%2F%2F127.0.0.1%3A5000%2Fcallback&state=s&resource=r";
        let (program, args) = browser_command(BrowserPlatform::Windows, url).unwrap();
        assert_eq!(program, "rundll32");
        assert_ne!(program.to_ascii_lowercase(), "cmd");
        assert_eq!(
            args,
            vec![
                "url.dll,FileProtocolHandler".to_string(),
                Url::parse(url).unwrap().to_string(),
            ]
        );
        assert_eq!(args.iter().filter(|arg| arg.contains('&')).count(), 1);
    }

    #[test]
    fn browser_command_uses_the_platform_opener() {
        assert_eq!(
            browser_command(BrowserPlatform::MacOs, "https://x/"),
            Some(("open", vec!["https://x/".to_string()]))
        );
        assert_eq!(
            browser_command(BrowserPlatform::Other, "https://x/"),
            Some(("xdg-open", vec!["https://x/".to_string()]))
        );
    }

    /// The opener must never see a local-file, share, or app scheme, even if a
    /// future caller forgets that discovery already filters endpoints.
    #[test]
    fn browser_command_refuses_non_web_schemes() {
        for bad in [
            "file:///tmp/authorize",
            "FILE:///tmp/authorize",
            "smb://host/share",
            "javascript:alert(1)",
            "kloop://open",
            "not a url",
        ] {
            assert_eq!(browser_command(BrowserPlatform::MacOs, bad), None, "{bad}");
        }
    }

    /// Plain http is accepted on every host; only the scheme is judged.
    #[test]
    fn browser_command_accepts_https_and_any_http_host() {
        for good in [
            "https://as.example.com/authorize?response_type=code",
            "http://127.0.0.1:5000/callback",
            "http://as.example.com/authorize",
        ] {
            assert!(
                browser_command(BrowserPlatform::Other, good).is_some(),
                "{good}"
            );
        }
    }

    /// The opener gets the parsed URL, so leading whitespace or backslash
    /// rewrites cannot make it open something other than what was checked.
    #[test]
    fn browser_command_hands_over_the_parsed_url() {
        for raw in [
            "  https://as.example.com/a?b=c  ",
            "http:\\\\as.example.com\\a",
        ] {
            let parsed = Url::parse(raw).unwrap().to_string();
            let (_, args) = browser_command(BrowserPlatform::MacOs, raw).unwrap();
            assert_eq!(args, vec![parsed]);
        }
    }

    fn store_in(tag: &str) -> (CredentialStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kloop-oauth-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = dir.join("mcp-oauth.json");
        let _ = std::fs::remove_file(&path);
        (CredentialStore::new(path.clone()), path)
    }

    fn outcome(access: &str, refresh: &str) -> LoginOutcome {
        LoginOutcome {
            client_auth: Default::default(),
            token: OAuthToken {
                access_token: access.into(),
                refresh_token: Some(refresh.into()),
                expires_at: Some(9999),
                scope: Some("s".into()),
            },
            client_id: "client-1".into(),
            token_endpoint: "https://as/token".into(),
            resource: "https://mcp.example.com/mcp".into(),
            credential_id: "cred-login".into(),
        }
    }

    fn expired_outcome(access: &str, refresh: &str) -> LoginOutcome {
        let mut outcome = outcome(access, refresh);
        outcome.token.expires_at = Some(0);
        outcome
    }

    fn expired_outcome_at(endpoint: &str, access: &str, refresh: &str) -> LoginOutcome {
        let mut outcome = expired_outcome(access, refresh);
        outcome.token_endpoint = endpoint.to_string();
        outcome
    }

    /// The key is the configured URL even when the server calls itself something
    /// else, and a client secret survives the file.
    #[test]
    fn a_login_is_found_by_url_with_its_audience_and_secret() {
        let (store, path) = store_in("audience");
        let url = "https://mcp.example.com/mcp";
        let mut login = outcome("at", "rt");
        login.resource = "https://mcp.example.com".into();
        login.client_auth = ClientAuth::Post("s3".into());
        store.save("gh", url, login.clone()).unwrap();
        let stored = store.get("gh", url).unwrap().unwrap();
        assert_eq!(
            stored,
            StoredCredential {
                client_id: login.client_id,
                client_auth: login.client_auth,
                token_endpoint: login.token_endpoint,
                resource: login.resource,
                credential_id: login.credential_id,
                token: login.token,
            }
        );
        assert_eq!(
            refresh_lock(&store, "gh", url).load().unwrap(),
            Some(stored.oauth_credential())
        );
        assert_eq!(store.get("gh", "https://mcp.example.com").unwrap(), None);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    fn refresh_lock(store: &CredentialStore, name: &str, url: &str) -> Box<dyn RefreshLock> {
        RefreshStore {
            store: store.clone(),
            key: credential_key(name, url),
        }
        .lock_for_refresh()
        .unwrap()
    }

    #[test]
    fn key_depends_on_both_name_and_url() {
        let a = credential_key("gh", "https://a/mcp");
        assert_ne!(a, credential_key("gh", "https://b/mcp"));
        assert_ne!(a, credential_key("other", "https://a/mcp"));
        // Stable for the same inputs.
        assert_eq!(a, credential_key("gh", "https://a/mcp"));
    }

    #[test]
    fn first_login_creates_a_private_store_before_locking_and_reading() {
        let (store, path) = store_in("first-login");
        let dir = path.parent().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                outcome("access", "refresh"),
            )
            .unwrap();
        assert_eq!(
            store
                .get("gh", "https://mcp.example.com/mcp")
                .unwrap()
                .unwrap()
                .token,
            outcome("access", "refresh").token
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A file written before `credential_id` existed no longer parses. A fresh
    /// login must replace it instead of failing, or the stale file would block
    /// re-login for every server.
    #[test]
    fn login_save_replaces_an_unparseable_store() {
        let (store, path) = store_in("replace-unparseable");
        std::fs::write(
            &path,
            r#"{"version":1,"credentials":{"legacy|0000000000000000":{"client_id":"c","token_endpoint":"https://as/token","resource":"https://mcp.example.com/mcp","access_token":"at-old","refresh_token":"rt-old","expires_at":0}}}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                outcome("at-new", "rt-new"),
            )
            .unwrap();
        let got = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(got.token.access_token, "at-new");
        assert_eq!(got.credential_id, "cred-login");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A single unreadable entry must not make a re-login drop the other
    /// servers' still-valid credentials.
    #[test]
    fn login_save_keeps_other_servers_when_one_entry_is_unreadable() {
        let (store, path) = store_in("salvage-other-servers");
        let invalid_key = credential_key("a", "https://mcp.example.com/mcp");
        let kept_key = credential_key("b", "https://b.example.com/mcp");
        let mut credentials = serde_json::Map::new();
        credentials.insert(
            invalid_key,
            serde_json::json!({
                "client_id": "c",
                "token_endpoint": "https://as/token",
                "resource": "https://mcp.example.com/mcp",
                "credential_id": "cred-a",
                "access_token": "at-a",
                "refresh_token": "rt-a",
                "expires_at": "not-a-number",
            }),
        );
        credentials.insert(
            kept_key,
            serde_json::json!({
                "client_id": "c",
                "token_endpoint": "https://as/token",
                "resource": "https://b.example.com/mcp",
                "credential_id": "cred-b",
                "access_token": "at-b",
                "refresh_token": "rt-b",
                "expires_at": 9999,
            }),
        );
        let file = serde_json::json!({"version": 1, "credentials": credentials});
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        store
            .save(
                "a",
                "https://mcp.example.com/mcp",
                outcome("at-new", "rt-new"),
            )
            .unwrap();
        let kept = store
            .get("b", "https://b.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(kept.token.access_token, "at-b");
        let relogged = store
            .get("a", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(relogged.token.access_token, "at-new");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn concurrent_store_instances_preserve_every_login() {
        let (store, path) = store_in("parallel-logins");
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let workers: Vec<_> = (0..16)
            .map(|index| {
                let store = store.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    store
                        .save(
                            &format!("server-{index}"),
                            "https://mcp.example.com/mcp",
                            outcome("access", "refresh"),
                        )
                        .unwrap();
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let expected: BTreeMap<_, _> = (0..16)
            .map(|index| {
                (
                    credential_key(&format!("server-{index}"), "https://mcp.example.com/mcp"),
                    StoredCredential {
                        client_auth: Default::default(),
                        client_id: "client-1".into(),
                        token_endpoint: "https://as/token".into(),
                        resource: "https://mcp.example.com/mcp".into(),
                        token: outcome("access", "refresh").token,
                        credential_id: "cred-login".into(),
                    },
                )
            })
            .collect();
        assert_eq!(store.read().unwrap().credentials, expected);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn save_then_get_round_trips_and_url_change_invalidates() {
        let (store, path) = store_in("roundtrip");
        store
            .save("gh", "https://mcp.example.com/mcp", outcome("at-1", "rt-1"))
            .unwrap();
        let got = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(got.client_id, "client-1");
        assert_eq!(got.token.access_token, "at-1");
        // A different URL for the same name has no entry (token invalidated).
        assert!(
            store
                .get("gh", "https://mcp.example.com/other")
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    async fn held_token_endpoint(
        body: &'static str,
    ) -> (
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        use tokio::io::AsyncReadExt as _;
        use tokio::io::AsyncWriteExt as _;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut started_tx = Some(started_tx);
            let mut release_rx = Some(release_rx);
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf).await;
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tx) = started_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.take() {
                    let _ = rx.await;
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        (endpoint, requests, started_rx, release_tx)
    }

    #[test]
    fn refresh_store_writes_only_when_the_stored_credential_is_expected() {
        let (store, path) = store_in("refresh-cas");
        store
            .save("gh", "https://mcp.example.com/mcp", outcome("at-1", "rt-1"))
            .unwrap();
        let expected = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap()
            .oauth_credential();
        let refreshed = OAuthCredential {
            resource: expected.resource.clone(),
            client_auth: Default::default(),
            credential_id: "cred-test".into(),
            token_endpoint: expected.token_endpoint.clone(),
            client_id: expected.client_id.clone(),
            token: OAuthToken {
                access_token: "at-2".into(),
                refresh_token: Some("rt-2".into()),
                expires_at: Some(12345),
                scope: Some("s".into()),
            },
        };
        let lock = refresh_lock(&store, "gh", "https://mcp.example.com/mcp");
        assert_eq!(
            lock.store(&expected, &refreshed).unwrap(),
            StoreResult::Stored
        );
        let got = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(got.oauth_credential(), refreshed);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn refresh_store_does_not_overwrite_a_newer_login() {
        let (store, path) = store_in("refresh-replaced");
        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                outcome("at-old", "rt-old"),
            )
            .unwrap();
        let expected = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap()
            .oauth_credential();
        let mut fresh_login = outcome("at-login", "rt-login");
        fresh_login.client_id = "client-dcr-new".into();
        fresh_login.token_endpoint = "https://new-as/token".into();
        store
            .save("gh", "https://mcp.example.com/mcp", fresh_login)
            .unwrap();
        let refreshed = OAuthCredential {
            resource: expected.resource.clone(),
            client_auth: Default::default(),
            credential_id: "cred-test".into(),
            token_endpoint: expected.token_endpoint.clone(),
            client_id: expected.client_id.clone(),
            token: OAuthToken {
                access_token: "at-refreshed".into(),
                refresh_token: Some("rt-refreshed".into()),
                expires_at: Some(12345),
                scope: None,
            },
        };
        let lock = refresh_lock(&store, "gh", "https://mcp.example.com/mcp");
        let result = lock.store(&expected, &refreshed).unwrap();
        let StoreResult::Replaced(winner) = result else {
            panic!("expected a replacement, got {result:?}");
        };
        assert_eq!(winner.client_id, "client-dcr-new");
        assert_eq!(winner.token_endpoint, "https://new-as/token");
        assert_eq!(winner.token.access_token, "at-login");
        let got = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(got.oauth_credential(), *winner);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn refresh_store_does_not_revive_a_removed_entry() {
        let (store, path) = store_in("refresh-removed");
        store
            .save("gh", "https://mcp.example.com/mcp", outcome("at-1", "rt-1"))
            .unwrap();
        let expected = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap()
            .oauth_credential();
        std::fs::remove_file(&path).unwrap();
        let refreshed = OAuthCredential {
            resource: expected.resource.clone(),
            client_auth: Default::default(),
            credential_id: "cred-test".into(),
            token_endpoint: expected.token_endpoint.clone(),
            client_id: expected.client_id.clone(),
            token: OAuthToken {
                access_token: "at-2".into(),
                refresh_token: Some("rt-2".into()),
                expires_at: Some(12345),
                scope: None,
            },
        };
        let lock = refresh_lock(&store, "gh", "https://mcp.example.com/mcp");
        assert_eq!(
            lock.store(&expected, &refreshed).unwrap(),
            StoreResult::Removed
        );
        assert!(
            store
                .get("gh", "https://mcp.example.com/mcp")
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    async fn wait_started(
        started: tokio::sync::oneshot::Receiver<()>,
        caller: &mut tokio::task::JoinHandle<Result<String>>,
    ) {
        tokio::select! {
            result = started => result.expect("held token endpoint exited before receiving a request"),
            outcome = &mut *caller => panic!("caller finished before reaching token endpoint: {outcome:?}"),
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("timed out waiting for token endpoint request"),
        }
    }

    #[tokio::test]
    async fn a_cancelled_caller_still_writes_the_rotated_token() {
        let (endpoint, requests, started, release) = held_token_endpoint(
            r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#,
        )
        .await;
        let (store, path) = store_in("cancel-refresh");
        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                expired_outcome_at(&endpoint, "at-old", "rt-old"),
            )
            .unwrap();
        let store = Arc::new(store);
        let session = store
            .session_for("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;
        caller.abort();
        let _ = caller.await;
        release.send(()).unwrap();

        session
            .wait_for_refreshes(std::time::Duration::from_secs(2))
            .await;

        let credential = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .expect("rotated token must reach the store");
        assert_eq!(credential.token.access_token, "at-new");
        assert_eq!(credential.token.refresh_token.as_deref(), Some("rt-new"));
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Holding the real per-credential file lock (`mcp-oauth-refresh-*.lock`)
    /// deterministically blocks a peer session's refresh until the lock drops,
    /// while `save` (`mcp-oauth.lock`) still completes and is adopted on wakeup.
    #[tokio::test]
    async fn a_held_refresh_lock_file_blocks_a_peer_until_release() {
        let (endpoint, requests, _started, _release) = held_token_endpoint(
            r#"{"access_token":"at-unexpected","refresh_token":"rt-unexpected","expires_in":3600}"#,
        )
        .await;
        let (store, path) = store_in("held-lock-file");
        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                expired_outcome_at(&endpoint, "at-old", "rt-old"),
            )
            .unwrap();
        let store = Arc::new(store);
        let session = store
            .session_for("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();

        // Take the real OS file lock directly before the session starts.
        let peer_lock = refresh_lock(&store, "gh", "https://mcp.example.com/mcp");
        let mut peer_call = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut peer_call)
                .await
                .is_err(),
            "peer refresh must stay blocked while the OS refresh lock file is held"
        );

        let mut peer_result = outcome("at-peer", "rt-peer");
        peer_result.token_endpoint = endpoint;
        peer_result.token.expires_at = None;
        store
            .save("gh", "https://mcp.example.com/mcp", peer_result)
            .unwrap();
        drop(peer_lock);

        assert_eq!(peer_call.await.unwrap().unwrap(), "at-peer");
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Best-effort concurrent test over two sessions sharing the real store
    /// (OS `flock`/`LockFileEx` exposes no waiter notification; the blocking
    /// contract itself is pinned deterministically above).
    #[tokio::test]
    async fn concurrent_sessions_over_one_store_refresh_only_once() {
        let (endpoint, requests, started, release) = held_token_endpoint(
            r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":3600}"#,
        )
        .await;
        let (store, path) = store_in("shared-refresh");
        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                expired_outcome_at(&endpoint, "at-old", "rt-old"),
            )
            .unwrap();
        let store = Arc::new(store);
        let first = store
            .session_for("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        let second = store
            .session_for("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();

        let mut first_call = tokio::spawn({
            let first = Arc::clone(&first);
            async move { first.bearer().await }
        });
        wait_started(started, &mut first_call).await;
        let second_call = tokio::spawn({
            let second = Arc::clone(&second);
            async move { second.bearer().await }
        });
        // Give the second session a moment to contend on the per-credential
        // file lock before releasing the first refresh.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        release.send(()).unwrap();

        assert_eq!(first_call.await.unwrap().unwrap(), "at-new");
        assert_eq!(second_call.await.unwrap().unwrap(), "at-new");
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        let credential = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(credential.token.access_token, "at-new");
        assert_eq!(credential.token.refresh_token.as_deref(), Some("rt-new"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The per-credential refresh lock does not hold `mcp-oauth.lock` across
    /// the network call: a fresh login can save immediately while a refresh is
    /// in flight, and wins through compare-and-swap.
    #[tokio::test]
    async fn login_during_an_in_flight_refresh_is_not_blocked_and_wins() {
        let (endpoint, _requests, started, release) = held_token_endpoint(
            r#"{"access_token":"at-refreshed","refresh_token":"rt-refreshed","expires_in":3600}"#,
        )
        .await;
        let (store, path) = store_in("login-during-refresh");
        store
            .save(
                "gh",
                "https://mcp.example.com/mcp",
                expired_outcome_at(&endpoint, "at-old", "rt-old"),
            )
            .unwrap();
        let store = Arc::new(store);
        let session = store
            .session_for("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        let mut caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        wait_started(started, &mut caller).await;

        let mut fresh_login = outcome("at-login", "rt-login");
        fresh_login.client_id = "client-login".into();
        fresh_login.token_endpoint = "https://new-as/token".into();
        fresh_login.token.expires_at = None;
        store
            .save("gh", "https://mcp.example.com/mcp", fresh_login)
            .unwrap();
        release.send(()).unwrap();

        assert_eq!(caller.await.unwrap().unwrap(), "at-login");
        let stored = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(stored.client_id, "client-login");
        assert_eq!(stored.token_endpoint, "https://new-as/token");
        assert_eq!(stored.token.access_token, "at-login");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn note_sink_uses_the_installed_frontend_channel_and_resets_on_drop() {
        let sink = NoteSink::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        {
            let _reset = sink.reset_on_drop();
            sink.install(Arc::new(move |message: &str| {
                recorder.lock().unwrap().push(message.to_string());
            }));
            sink.emit("warning text");
        }
        assert_eq!(*seen.lock().unwrap(), vec!["warning text".to_string()]);
        assert!(sink.sink.lock().unwrap().is_none());
    }

    #[test]
    fn session_for_is_none_without_a_token() {
        let (store, path) = store_in("none");
        let store = Arc::new(store);
        assert!(
            store
                .session_for("gh", "https://mcp.example.com/mcp")
                .unwrap()
                .is_none()
        );
        store
            .save("gh", "https://mcp.example.com/mcp", outcome("at-1", "rt-1"))
            .unwrap();
        assert!(
            store
                .session_for("gh", "https://mcp.example.com/mcp")
                .unwrap()
                .is_some()
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn private_store_rejects_open_permissions_and_symlinks() {
        use std::os::unix::fs::PermissionsExt as _;

        let (store, path) = store_in("private-boundary");
        std::fs::write(&path, "{\"version\":1,\"credentials\":{}}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.read().is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let link = path.with_file_name("linked-oauth.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(CredentialStore::new(link).read().is_err());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn stored_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let (store, path) = store_in("perms");
        store
            .save("gh", "https://mcp.example.com/mcp", outcome("at-1", "rt-1"))
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
