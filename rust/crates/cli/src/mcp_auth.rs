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

use kloop_mcp::oauth::LoginOutcome;
use kloop_mcp::oauth::OAuthSession;
use kloop_mcp::oauth::OAuthToken;
use kloop_mcp::oauth::RefreshLock;
use kloop_mcp::oauth::StoreResult;
use kloop_mcp::oauth::TokenStore;
use kloop_mcp::oauth::login;

use crate::mcp::McpTransport;
use crate::mcp::load_mcp_servers;
use crate::user_config::UserConfig;

const OAUTH_STORE_LABEL: &str = "~/.kloop/mcp-oauth.json";

/// One stored credential. `resource` doubles as the RFC 8707 audience the
/// refresh binds to and the server URL the store key is derived from; the token
/// fields flatten in so the JSON is one flat object per server.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct StoredCredential {
    client_id: String,
    token_endpoint: String,
    resource: String,
    #[serde(flatten)]
    token: OAuthToken,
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

impl NoteSink {
    pub fn install(&self, note: kloop_tui::NoteFn) {
        *self.sink.lock().unwrap() = Some(note);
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
            Some(raw) => serde_json::from_str(&raw).context("cannot parse ~/.kloop/mcp-oauth.json"),
            None => Ok(StoreFile::default()),
        }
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
    fn save(&self, name: &str, outcome: LoginOutcome) -> Result<()> {
        let _lock = self.lock()?;
        let mut file = self.read()?;
        file.version = 1;
        file.credentials.insert(
            credential_key(name, &outcome.resource),
            StoredCredential {
                client_id: outcome.client_id,
                token_endpoint: outcome.token_endpoint,
                resource: outcome.resource,
                token: outcome.token,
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
            cred.token_endpoint,
            cred.client_id,
            cred.resource,
            cred.token,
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
    fn load(&self) -> Result<Option<OAuthToken>> {
        Ok(self
            .store
            .read()?
            .credentials
            .remove(&self.key)
            .map(|credential| credential.token))
    }

    fn store(&self, expected: &OAuthToken, new: &OAuthToken) -> Result<StoreResult> {
        let _lock = self.store.lock()?;
        let mut file = self.store.read()?;
        let Some(credential) = file.credentials.get_mut(&self.key) else {
            return Ok(StoreResult::Removed);
        };
        if credential.token != *expected {
            return Ok(StoreResult::Replaced(credential.token.clone()));
        }
        credential.token = new.clone();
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
    store.save(server_name, outcome)?;
    println!("\n✓ Logged in to '{server_name}'. Token saved to {OAUTH_STORE_LABEL}.");
    Ok(())
}

/// Best-effort browser open. The URL is always printed too, so a failure here
/// (headless box, no handler) is harmless — the user pastes it.
fn open_browser(url: &str) {
    let (program, args) = browser_command(current_browser_platform(), url);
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

/// The handler command for one platform. Windows must not go through `cmd`:
/// the authorization URL joins its query with `&`, which `Command` neither
/// quotes nor escapes, so `cmd /C start` hands the browser a truncated URL and
/// runs the rest as commands. `rundll32` receives the whole URL as one argv
/// element and no shell parses it.
fn browser_command(platform: BrowserPlatform, url: &str) -> (&'static str, Vec<String>) {
    match platform {
        BrowserPlatform::MacOs => ("open", vec![url.to_string()]),
        BrowserPlatform::Windows => (
            "rundll32",
            vec!["url.dll,FileProtocolHandler".to_string(), url.to_string()],
        ),
        BrowserPlatform::Other => ("xdg-open", vec![url.to_string()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The authorization URL's query is joined with `&`; on Windows the URL
    /// must reach the protocol handler as one argv element, with no `cmd`
    /// in between to split it.
    #[test]
    fn windows_browser_command_keeps_the_whole_authorize_url_as_one_argument() {
        let url = "https://as.example.com/authorize?response_type=code&client_id=c\
                   &redirect_uri=http%3A%2F%2F127.0.0.1%3A5000%2Fcallback&state=s&resource=r";
        let (program, args) = browser_command(BrowserPlatform::Windows, url);
        assert_eq!(program, "rundll32");
        assert_ne!(program.to_ascii_lowercase(), "cmd");
        assert_eq!(args, vec!["url.dll,FileProtocolHandler", url]);
        assert_eq!(args.iter().filter(|arg| arg.contains('&')).count(), 1);
    }

    #[test]
    fn browser_command_uses_the_platform_opener() {
        assert_eq!(
            browser_command(BrowserPlatform::MacOs, "https://x/"),
            ("open", vec!["https://x/".to_string()])
        );
        assert_eq!(
            browser_command(BrowserPlatform::Other, "https://x/"),
            ("xdg-open", vec!["https://x/".to_string()])
        );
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
            token: OAuthToken {
                access_token: access.into(),
                refresh_token: Some(refresh.into()),
                expires_at: Some(9999),
                scope: Some("s".into()),
            },
            client_id: "client-1".into(),
            token_endpoint: "https://as/token".into(),
            resource: "https://mcp.example.com/mcp".into(),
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
        store.save("gh", outcome("access", "refresh")).unwrap();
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
                        .save(&format!("server-{index}"), outcome("access", "refresh"))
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
                        client_id: "client-1".into(),
                        token_endpoint: "https://as/token".into(),
                        resource: "https://mcp.example.com/mcp".into(),
                        token: outcome("access", "refresh").token,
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
        store.save("gh", outcome("at-1", "rt-1")).unwrap();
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

    #[test]
    fn refresh_store_writes_only_when_the_stored_token_is_expected() {
        let (store, path) = store_in("refresh-cas");
        store.save("gh", outcome("at-1", "rt-1")).unwrap();
        let expected = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap()
            .token;
        let refreshed = OAuthToken {
            access_token: "at-2".into(),
            refresh_token: Some("rt-2".into()),
            expires_at: Some(12345),
            scope: Some("s".into()),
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
        assert_eq!(got.token, refreshed);
        assert_eq!(got.client_id, "client-1"); // untouched
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn refresh_store_does_not_overwrite_a_newer_login() {
        let (store, path) = store_in("refresh-replaced");
        store.save("gh", outcome("at-old", "rt-old")).unwrap();
        let expected = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap()
            .token;
        store.save("gh", outcome("at-login", "rt-login")).unwrap();
        let refreshed = OAuthToken {
            access_token: "at-refreshed".into(),
            refresh_token: Some("rt-refreshed".into()),
            expires_at: Some(12345),
            scope: None,
        };
        let lock = refresh_lock(&store, "gh", "https://mcp.example.com/mcp");
        let result = lock.store(&expected, &refreshed).unwrap();
        let StoreResult::Replaced(winner) = result else {
            panic!("expected a replacement, got {result:?}");
        };
        assert_eq!(winner.access_token, "at-login");
        let got = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(got.token, winner);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn refresh_store_does_not_revive_a_removed_entry() {
        let (store, path) = store_in("refresh-removed");
        store.save("gh", outcome("at-1", "rt-1")).unwrap();
        let expected = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap()
            .token;
        std::fs::remove_file(&path).unwrap();
        let refreshed = OAuthToken {
            access_token: "at-2".into(),
            refresh_token: Some("rt-2".into()),
            expires_at: Some(12345),
            scope: None,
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

    #[tokio::test]
    async fn a_cancelled_caller_still_writes_the_rotated_token() {
        use serde_json::json;
        use wiremock::Mock;
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;
        use wiremock::matchers::method;
        use wiremock::matchers::path;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(300))
                    .set_body_json(json!({
                        "access_token": "at-new",
                        "refresh_token": "rt-new",
                        "expires_in": 3600,
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let (store, path) = store_in("cancel-refresh");
        store
            .save(
                "gh",
                expired_outcome_at(&format!("{}/token", server.uri()), "at-old", "rt-old"),
            )
            .unwrap();
        let store = Arc::new(store);
        let session = store
            .session_for("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        let caller = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.bearer().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        caller.abort();
        let _ = caller.await;

        session
            .wait_for_refreshes(std::time::Duration::from_secs(2))
            .await;

        let credential = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .expect("rotated token must reach the store");
        assert_eq!(credential.token.access_token, "at-new");
        assert_eq!(credential.token.refresh_token.as_deref(), Some("rt-new"));
        server.verify().await;
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn two_sessions_over_one_store_refresh_only_once() {
        use serde_json::json;
        use wiremock::Mock;
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;
        use wiremock::matchers::method;
        use wiremock::matchers::path;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "at-new", "expires_in": 3600})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let (store, path) = store_in("shared-refresh");
        store
            .save(
                "gh",
                expired_outcome_at(&format!("{}/token", server.uri()), "at-old", "rt-old"),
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

        assert_eq!(first.bearer().await.unwrap(), "at-new");
        assert_eq!(second.bearer().await.unwrap(), "at-new");
        server.verify().await;
        let credential = store
            .get("gh", "https://mcp.example.com/mcp")
            .unwrap()
            .unwrap();
        assert_eq!(credential.token.access_token, "at-new");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn note_sink_uses_the_installed_frontend_channel() {
        let sink = NoteSink::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        sink.install(Arc::new(move |message: &str| {
            recorder.lock().unwrap().push(message.to_string());
        }));
        sink.emit("warning text");
        assert_eq!(*seen.lock().unwrap(), vec!["warning text".to_string()]);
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
        store.save("gh", outcome("at-1", "rt-1")).unwrap();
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
        store.save("gh", outcome("at-1", "rt-1")).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
