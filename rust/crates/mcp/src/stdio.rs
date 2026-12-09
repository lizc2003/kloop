//! The stdio transport: newline-delimited JSON (one object per line) over a
//! child process's byte streams. A background reader task owns the read half
//! and routes responses to pending requests by id; everything above the
//! [`Transport`] impl — handshake, pagination, tools/call — lives in `lib.rs`
//! and never sees these types.

use std::collections::BTreeMap;
use std::collections::HashMap;
#[cfg(any(unix, windows, test))]
use std::ffi::OsStr;
#[cfg(any(unix, windows, test))]
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::anyhow;
use anyhow::bail;
use kloop_process_spawn::ProcessSpec;
use kloop_process_spawn::ProcessStdio;
use kloop_process_spawn::ProcessTreeChild;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncBufRead;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncRead;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::sync::oneshot;

use crate::MAX_WIRE_MESSAGE_BYTES;
use crate::McpNotification;
use crate::McpRpcError;
use crate::McpTransportFailure;
use crate::McpTransportHealth;
use crate::McpTransportState;
use crate::Transport;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;
type SharedWriter = Arc<tokio::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>>;

/// `notifications/initialized` and other fire-and-forget writes reuse the
/// handshake budget; a pipe that never drains must not pin the write lock.
const NOTIFY_TIMEOUT: Duration = crate::HANDSHAKE_TIMEOUT;

/// A reader-task refusal write is best effort: it never queues behind a
/// request write and never holds up reading stdout.
const REFUSAL_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// A cancellation notice is abandoned with its request, so it runs on its own
/// task and gets its own bound; the caller has already returned.
const CANCEL_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_REASON_CANCELLED: &str = "request cancelled by the client";
const CANCEL_REASON_TIMEOUT: &str = "request timed out";

/// Set once the whole request frame (including flush) is on the wire. A
/// dropped future that never reached this point wrote nothing worth
/// cancelling; one interrupted mid-write is closed by the in-write guard.
#[derive(Default)]
struct WriteProgress {
    sent: std::sync::atomic::AtomicBool,
}

/// The in-flight marker for one request. The response reader removes the entry
/// when it routes a reply, so an entry still present at drop means the caller
/// abandoned the request before it was answered. That is when the server is
/// told, on a detached task, so `Drop` never waits on the pipe.
struct PendingRequest {
    id: u64,
    cancellable: bool,
    reason: &'static str,
    progress: WriteProgress,
    pending: Pending,
    writer: SharedWriter,
    health: tokio::sync::watch::Sender<McpTransportHealth>,
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        let abandoned = self.pending.lock().unwrap().remove(&self.id).is_some();
        if !self.progress.sent.load(Ordering::Acquire) {
            // A half-written frame was already closed by the guard inside
            // `write_line_before`, while the writer lock was still held.
            return;
        }
        if !abandoned || !self.cancellable || self.health.borrow().is_closed() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let message = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": self.id, "reason": self.reason},
        });
        let writer = self.writer.clone();
        let pending = self.pending.clone();
        let health = self.health.clone();
        handle.spawn(async move {
            let deadline = tokio::time::Instant::now() + CANCEL_WRITE_TIMEOUT;
            // Concurrent cancellations (an interrupted parallel batch) must
            // each reach the server: wait for the writer on this detached
            // task instead of dropping the notice on contention.
            let Ok(mut writer) = tokio::time::timeout_at(deadline, writer.lock()).await else {
                return;
            };
            if health.borrow().is_closed() {
                return;
            }
            let mut line = message.to_string();
            line.push('\n');
            let write = async {
                writer
                    .write_all(line.as_bytes())
                    .await
                    .context("mcp cancel write failed")?;
                writer.flush().await.context("mcp cancel flush failed")
            };
            if !matches!(tokio::time::timeout_at(deadline, write).await, Ok(Ok(()))) {
                // A failed or stalled write may have left a partial frame, so
                // the link is no longer usable.
                publish_transport_state(
                    &health,
                    McpTransportState::Closed(McpTransportFailure::WriteFailed),
                );
                fail_pending(&pending, "mcp transport closed");
            }
        });
    }
}

/// The stdio transport: newline-delimited JSON over a child process's (or, in
/// tests, a duplex pipe's) byte streams. A background reader task routes
/// responses to pending requests by id.
pub(crate) struct StdioTransport {
    writer: SharedWriter,
    pending: Pending,
    notifications: tokio::sync::broadcast::Sender<McpNotification>,
    tool_catalog_revision: tokio::sync::watch::Sender<u64>,
    health: tokio::sync::watch::Sender<McpTransportHealth>,
    next_id: AtomicU64,
    reader: Mutex<Option<tokio::task::JoinHandle<()>>>,
    child: Mutex<Option<ProcessTreeChild>>,
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.abort();
    }
}

/// The value the child will actually receive for `name`. The child environment
/// is merged as a case-insensitive map in `env`'s ascending key order, so when
/// two spellings are configured the last one wins.
#[cfg(any(windows, test))]
fn configured_env<'a>(env: &'a BTreeMap<String, String>, name: &str) -> Option<&'a OsStr> {
    env.iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| OsStr::new(value))
}

/// On Unix the environment is case-sensitive, so only an exact `PATH` key
/// changes what the child's `execvp` searches.
#[cfg(unix)]
fn configured_path(env: &BTreeMap<String, String>) -> Option<&OsStr> {
    env.get("PATH").map(OsStr::new)
}

/// Absolute fallback when the effective `PATH` has no absolute entry. Neither
/// `execvp` nor a Bash started with an unset `PATH` treats that as an empty
/// list: both fall back to a default that can include the current directory,
/// so the child always gets an explicit, absolute list instead.
#[cfg(unix)]
const FALLBACK_PATH: &str = "/usr/bin:/bin";

#[cfg(unix)]
fn unix_search_path(configured: Option<&OsStr>, cwd: &std::path::Path) -> Result<OsString> {
    let path = configured
        .map(OsStr::to_os_string)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let path = absolute_search_path(&path, cwd)?;
    Ok(if path.is_empty() {
        OsString::from(FALLBACK_PATH)
    } else {
        path
    })
}

/// Keep only entries that name an absolute directory. A Windows root-relative
/// entry (`\tools`) is made absolute against the child cwd; empty and other
/// relative entries are dropped before they can resolve against the project.
#[cfg(any(unix, windows))]
fn absolute_search_path(path: &OsStr, cwd: &std::path::Path) -> Result<OsString> {
    std::env::join_paths(std::env::split_paths(path).filter_map(|dir| {
        let dir = if dir.is_absolute() {
            dir
        } else if dir.has_root() {
            // A root-relative entry such as `\tools` names the current drive's
            // root, not the cwd. Make it explicit so the child resolves the
            // same directory the command was resolved from.
            cwd.join(dir)
        } else {
            return None;
        };
        dir.is_absolute().then_some(dir)
    }))
    .context("cannot construct the MCP server PATH")
}

impl StdioTransport {
    pub(crate) fn spawn(command: &[String], env: &BTreeMap<String, String>) -> Result<Self> {
        let (program, args) = command
            .split_first()
            .context("mcp server command must not be empty")?;
        // The shared process-tree spawner gives the server its own process
        // group / Job Object: shutting down an `npx`-style launcher must take
        // the grandchild server with it, not leave it as an orphan.
        let cwd = std::env::current_dir().context("mcp server working directory")?;
        let mut spec = ProcessSpec::new(program, cwd);
        for arg in args {
            spec.arg(arg);
        }
        for (name, value) in env {
            spec.env(name, value);
        }
        #[cfg(windows)]
        {
            let path = configured_env(env, "PATH")
                .map(OsStr::to_os_string)
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            let path = absolute_search_path(&path, &spec.cwd)?;
            spec.executable = kloop_process_spawn::resolve_program(
                program,
                &spec.cwd,
                Some(&path),
                configured_env(env, "PATHEXT"),
            );
            // 脚本内部也会按 PATH 查找裸命令，因此子进程要用同一份值。
            // 最后写入以覆盖配置中的所有 PATH 拼写，包括过滤结果为空时。
            spec.env("PATH", path);
        }
        #[cfg(unix)]
        {
            let path = unix_search_path(configured_path(env), &spec.cwd)?;
            spec.executable =
                kloop_process_spawn::resolve_program(program, &spec.cwd, Some(&path), None);
            if !spec.executable.is_absolute() {
                bail!(
                    "cannot resolve MCP server '{program}' to an executable in an absolute PATH entry"
                );
            }
            spec.env("PATH", path);
        }
        spec.stdin = ProcessStdio::Pipe;
        spec.stdout = ProcessStdio::Pipe;
        spec.stderr = ProcessStdio::Null;
        let mut child = kloop_process_spawn::spawn_process_tree(spec)
            .with_context(|| format!("cannot spawn mcp server '{program}'"))?;
        let stdin = child.take_stdin().context("mcp child stdin unavailable")?;
        let stdout = child
            .take_stdout()
            .context("mcp child stdout unavailable")?;
        Ok(Self::over(stdout, stdin, Some(child)))
    }

    pub(crate) fn over(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        child: Option<ProcessTreeChild>,
    ) -> Self {
        let writer: SharedWriter = Arc::new(tokio::sync::Mutex::new(Box::new(writer)));
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let (notifications, _) = tokio::sync::broadcast::channel(32);
        let (health, _) = tokio::sync::watch::channel(McpTransportHealth::healthy());
        let (tool_catalog_revision, _) = tokio::sync::watch::channel(0);
        let reader_task = tokio::spawn(read_loop(
            reader,
            writer.clone(),
            pending.clone(),
            notifications.clone(),
            health.clone(),
            tool_catalog_revision.clone(),
        ));
        StdioTransport {
            writer,
            pending,
            notifications,
            tool_catalog_revision,
            health,
            next_id: AtomicU64::new(1),
            reader: Mutex::new(Some(reader_task)),
            child: Mutex::new(child),
        }
    }

    fn publish_health(&self, state: McpTransportState) {
        publish_transport_state(&self.health, state);
    }

    fn close_local(&self, failure: McpTransportFailure) {
        self.publish_health(McpTransportState::Closed(failure));
        if let Some(reader) = self.reader.lock().unwrap().take() {
            reader.abort();
        }
        fail_pending(&self.pending, "mcp transport closed");
    }
}

fn publish_transport_state(
    health: &tokio::sync::watch::Sender<McpTransportHealth>,
    state: McpTransportState,
) {
    health.send_if_modified(|current| {
        if current.is_closed() {
            return false;
        }
        current.state = state;
        true
    });
}

fn fail_pending(pending: &Pending, reason: &str) {
    let stranded: Vec<_> = pending.lock().unwrap().drain().collect();
    for (_, tx) in stranded {
        let _ = tx.send(Err(anyhow!(reason.to_string())));
    }
}

impl Transport for StdioTransport {
    fn request<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>> {
        Box::pin(async move {
            if self.health.borrow().is_closed() {
                bail!("{method}: MCP transport is closed");
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap().insert(id, tx);
            let mut pending_request = PendingRequest {
                id,
                // The spec forbids cancelling the handshake, and a cancelled
                // initialize would leave a half-open session behind.
                cancellable: method != "initialize",
                reason: CANCEL_REASON_CANCELLED,
                progress: WriteProgress::default(),
                pending: self.pending.clone(),
                writer: self.writer.clone(),
                health: self.health.clone(),
            };
            if self.health.borrow().is_closed() {
                bail!("{method}: MCP transport closed while registering the request");
            }
            let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            // One deadline covers queueing behind another write, the write
            // itself, and the response: a child that stops draining stdin
            // must not park this request (and the write lock) forever.
            let deadline = tokio::time::Instant::now() + timeout;
            if let Err(error) = write_line_before(
                &self.writer,
                &self.health,
                &self.pending,
                &msg,
                deadline,
                &pending_request.progress,
            )
            .await
            {
                self.close_local(McpTransportFailure::WriteFailed);
                return Err(error);
            }
            match tokio::time::timeout_at(deadline, rx).await {
                Ok(Ok(result)) => {
                    self.publish_health(McpTransportState::Healthy);
                    result
                }
                Ok(Err(_)) => {
                    self.publish_health(McpTransportState::Closed(
                        McpTransportFailure::ConnectionEof,
                    ));
                    Err(anyhow!("{method}: connection closed before response"))
                }
                Err(_) => {
                    pending_request.reason = CANCEL_REASON_TIMEOUT;
                    self.publish_health(McpTransportState::Degraded(
                        McpTransportFailure::RequestTimeout,
                    ));
                    Err(anyhow!("{method}: no response within {timeout:?}"))
                }
            }
        })
    }

    fn subscribe(&self) -> Option<tokio::sync::broadcast::Receiver<McpNotification>> {
        Some(self.notifications.subscribe())
    }

    fn tool_catalog_revision(&self) -> u64 {
        *self.tool_catalog_revision.borrow()
    }

    fn subscribe_tool_catalog(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        Some(self.tool_catalog_revision.subscribe())
    }

    fn subscribe_health(&self) -> Option<tokio::sync::watch::Receiver<McpTransportHealth>> {
        Some(self.health.subscribe())
    }

    fn notify<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if self.health.borrow().is_closed() {
                bail!("{method}: MCP transport is closed");
            }
            let msg = match params {
                Some(params) => json!({"jsonrpc": "2.0", "method": method, "params": params}),
                None => json!({"jsonrpc": "2.0", "method": method}),
            };
            let deadline = tokio::time::Instant::now() + NOTIFY_TIMEOUT;
            let progress = WriteProgress::default();
            if let Err(error) = write_line_before(
                &self.writer,
                &self.health,
                &self.pending,
                &msg,
                deadline,
                &progress,
            )
            .await
            {
                self.close_local(McpTransportFailure::WriteFailed);
                return Err(error);
            }
            self.publish_health(McpTransportState::Healthy);
            Ok(())
        })
    }

    fn abort(&self) {
        self.close_local(McpTransportFailure::ExplicitShutdown);
        if let Some(child) = self.child.lock().unwrap().as_ref() {
            let _ = child.killer().terminate();
        }
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.close_local(McpTransportFailure::ExplicitShutdown);
            let child = self.child.lock().unwrap().take();
            if let Some(mut child) = child {
                let _ = child.terminate_and_wait(Duration::from_secs(5)).await;
            }
        })
    }
}

/// Closes the link on any exit from a frame write that did not finish, while
/// the writer lock is still held. Marking health only after the lock is
/// released would let a queued writer pass its check and glue its frame to the
/// prefix; declaring this after the writer guard makes the drop order right.
struct PartialWrite<'a> {
    armed: bool,
    health: &'a tokio::sync::watch::Sender<McpTransportHealth>,
    pending: &'a Pending,
}

impl PartialWrite<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartialWrite<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        publish_transport_state(
            self.health,
            McpTransportState::Closed(McpTransportFailure::WriteFailed),
        );
        fail_pending(self.pending, "mcp transport closed");
    }
}

async fn write_line_before(
    writer: &SharedWriter,
    health: &tokio::sync::watch::Sender<McpTransportHealth>,
    pending: &Pending,
    msg: &Value,
    deadline: tokio::time::Instant,
    progress: &WriteProgress,
) -> Result<()> {
    let mut line = msg.to_string();
    line.push('\n');
    let write = async {
        let mut writer = writer.lock().await;
        // The close may have happened while this request waited for the lock
        // (a failed cancellation, an EOF): writing now would land after a
        // half frame the caller was already told is gone.
        if health.borrow().is_closed() {
            bail!("mcp write: transport closed before the request could be written");
        }
        // Declared after the writer guard so it drops first: error, timeout
        // and caller cancellation all close before the lock is handed on.
        let mut partial = PartialWrite {
            armed: true,
            health,
            pending,
        };
        writer
            .write_all(line.as_bytes())
            .await
            .context("mcp write failed")?;
        writer.flush().await.context("mcp flush failed")?;
        progress.sent.store(true, Ordering::Release);
        partial.disarm();
        Ok(())
    };
    tokio::time::timeout_at(deadline, write)
        .await
        .map_err(|_| anyhow!("mcp write: server did not accept the request in time"))?
}

/// The reader task's refusal write. It must not wait for the write lock — a
/// request write blocked on a full pipe would otherwise stop us reading, and a
/// server waiting for its stdout to drain would then block the whole link.
/// Losing the refusal only costs a server an answer to a request this client
/// does not support.
///
/// A stalled write is *not* harmless: cancelling `write_all` may leave a
/// partial frame in the pipe, and the next message would then be glued to it.
/// The caller closes the transport on `Err`.
async fn write_refusal(
    writer: &SharedWriter,
    health: &tokio::sync::watch::Sender<McpTransportHealth>,
    pending: &Pending,
    msg: &Value,
    timeout: Duration,
) -> Option<Result<()>> {
    let mut line = msg.to_string();
    line.push('\n');
    let Ok(writer_guard) = writer.try_lock() else {
        return None;
    };
    // A cancellation may have closed the link between the reader's check and
    // this lock; adding the refusal would then follow its half frame.
    if health.borrow().is_closed() {
        return None;
    }
    let write = async {
        let mut writer = writer_guard;
        // Same invariant as a request write: a refusal that fails or stalls
        // closes the link while this guard still holds the writer, before it
        // is released.
        let mut partial = PartialWrite {
            armed: true,
            health,
            pending,
        };
        writer
            .write_all(line.as_bytes())
            .await
            .context("mcp write failed")?;
        writer.flush().await.context("mcp flush failed")?;
        partial.disarm();
        Ok(())
    };
    Some(match tokio::time::timeout(timeout, write).await {
        Ok(result) => result,
        Err(_) => Err(anyhow!(
            "mcp write: refusal stalled and may have left a partial frame"
        )),
    })
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let (consumed, ended) = {
            let buffer = reader.fill_buf().await?;
            if buffer.is_empty() {
                if oversized {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("MCP message exceeds the {limit}-byte wire limit"),
                    ));
                }
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(line))
                };
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let take = newline.unwrap_or(buffer.len());
            if !oversized {
                if line.len().saturating_add(take) > limit {
                    oversized = true;
                } else {
                    line.extend_from_slice(&buffer[..take]);
                }
            }
            (take + usize::from(newline.is_some()), newline.is_some())
        };
        reader.consume(consumed);
        if ended {
            if oversized {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("MCP message exceeds the {limit}-byte wire limit"),
                ));
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

/// Reader half: routes responses to pending requests by id, refuses
/// server-to-client requests with -32601, publishes recognized notifications,
/// and fails every pending request on EOF.
async fn read_loop(
    reader: impl AsyncRead + Send + Unpin + 'static,
    writer: SharedWriter,
    pending: Pending,
    notifications: tokio::sync::broadcast::Sender<McpNotification>,
    health: tokio::sync::watch::Sender<McpTransportHealth>,
    tool_catalog_revision: tokio::sync::watch::Sender<u64>,
) {
    let mut reader = BufReader::new(reader);
    let (terminal_failure, terminal_error) = loop {
        let line = match read_bounded_line(&mut reader, MAX_WIRE_MESSAGE_BYTES).await {
            Ok(Some(line)) => line,
            Ok(None) => {
                break (
                    McpTransportFailure::ConnectionEof,
                    "mcp server closed the connection".to_string(),
                );
            }
            Err(error) => {
                let failure = if error.kind() == io::ErrorKind::InvalidData {
                    McpTransportFailure::MessageTooLarge
                } else {
                    McpTransportFailure::ReadFailed
                };
                break (failure, format!("mcp read failed: {error}"));
            }
        };
        // A closed link may already carry a half frame, and a close does not
        // always abort this task: stop before broadcasting or answering
        // anything else. Pending requests were failed by whoever closed.
        if health.borrow().is_closed() {
            return;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            continue; // stray non-JSON output; skip rather than kill the link
        };
        if msg.get("method").is_some() {
            if let Some(id) = msg.get("id") {
                let refusal = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": "method not supported by this client"},
                });
                if let Some(Err(error)) =
                    write_refusal(&writer, &health, &pending, &refusal, REFUSAL_WRITE_TIMEOUT).await
                {
                    break (
                        McpTransportFailure::WriteFailed,
                        format!("mcp write failed: {error}"),
                    );
                }
            } else if let Some(notification) = McpNotification::from_message(&msg) {
                if matches!(notification, McpNotification::ToolsListChanged) {
                    tool_catalog_revision.send_modify(|revision| {
                        *revision = revision
                            .checked_add(1)
                            .expect("MCP tool catalog revision exhausted");
                    });
                }
                let _ = notifications.send(notification);
            }
            continue;
        }
        let Some(id) = msg["id"].as_u64() else {
            continue;
        };
        let Some(tx) = pending.lock().unwrap().remove(&id) else {
            continue; // response to a timed-out request; drop
        };
        let outcome = match msg.get("error") {
            Some(err) => Err(anyhow::Error::new(McpRpcError {
                code: err["code"].as_i64().unwrap_or(0),
                message: err["message"].as_str().unwrap_or("unknown").to_string(),
            })),
            None => Ok(msg["result"].clone()),
        };
        let _ = tx.send(outcome);
    };
    // EOF, read failure, or an oversized frame: publish one bounded health
    // transition before failing every in-flight request.
    publish_transport_state(&health, McpTransportState::Closed(terminal_failure));
    fail_pending(&pending, &terminal_error);
}

#[cfg(test)]
mod wire_tests {
    use super::absolute_search_path;
    use super::configured_env;
    #[cfg(unix)]
    use super::configured_path;
    use super::read_bounded_line;
    use tokio::io::AsyncWriteExt;
    use tokio::io::BufReader;

    #[test]
    fn configured_env_matches_the_value_the_child_keeps() {
        let mut env = std::collections::BTreeMap::new();
        env.insert("PATHEXT".to_owned(), ".CMD".to_owned());
        env.insert("Pathext".to_owned(), ".EXE".to_owned());
        assert_eq!(
            configured_env(&env, "pathext"),
            Some(std::ffi::OsStr::new(".EXE"))
        );
        assert_eq!(configured_env(&env, "PATH"), None);
    }

    #[cfg(unix)]
    #[test]
    fn configured_path_is_case_sensitive_on_unix() {
        let mut env = std::collections::BTreeMap::new();
        env.insert("Path".to_owned(), "/wrong".to_owned());
        assert_eq!(configured_path(&env), None);
        env.insert("PATH".to_owned(), "/right".to_owned());
        assert_eq!(configured_path(&env), Some(std::ffi::OsStr::new("/right")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_empty_search_path_falls_back_to_absolute_directories() {
        use super::FALLBACK_PATH;
        use super::unix_search_path;

        let cwd = std::env::temp_dir();
        let relative = std::env::join_paths([".", "tools"]).unwrap();
        assert_eq!(
            unix_search_path(Some(relative.as_os_str()), &cwd).unwrap(),
            std::ffi::OsString::from(FALLBACK_PATH)
        );
        let absolute = std::env::join_paths([std::env::temp_dir()]).unwrap();
        assert_eq!(
            unix_search_path(Some(absolute.as_os_str()), &cwd).unwrap(),
            absolute
        );
    }

    #[test]
    fn absolute_search_path_keeps_absolute_and_rooted_entries_in_order() {
        use std::path::PathBuf;

        let root = std::env::temp_dir();
        let first = root.join("first");
        let second = root.join("second");
        let mut dirs = vec![PathBuf::from("."), first.clone(), PathBuf::from("tools")];
        #[cfg(windows)]
        dirs.extend([PathBuf::from(r"D:tools"), PathBuf::from(r"\tools")]);
        dirs.extend([second.clone(), PathBuf::new()]);
        let input = std::env::join_paths(dirs).unwrap();

        let filtered = absolute_search_path(&input, &root).unwrap();

        let mut expected = vec![first];
        // A root-relative entry is not cwd-relative; it is kept and made
        // explicit against the child cwd.
        #[cfg(windows)]
        expected.push(root.join(r"\tools"));
        expected.push(second);
        assert_eq!(
            std::env::split_paths(&filtered).collect::<Vec<_>>(),
            expected
        );
        let relative_only = std::env::join_paths([".", "tools"]).unwrap();
        assert!(
            absolute_search_path(&relative_only, &root)
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn batch_server_uses_the_filtered_path_for_its_own_lookup() {
        use super::StdioTransport;
        use std::collections::BTreeMap;
        use std::time::Duration;

        let bin = std::env::temp_dir().join(format!("kloop-mcp-path-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        let server = concat!(
            "@echo off\r\n",
            "if /i not \"%PATH%\"==\"%KLOOP_EXPECTED_PATH%\" exit /b 7\r\n",
            "call kloop-mcp-path-helper.cmd\r\n",
            "if errorlevel 1 exit /b 8\r\n",
            "exit /b 0\r\n",
        );
        std::fs::write(bin.join("kloop-mcp-path-server.cmd"), server).unwrap();
        std::fs::write(bin.join("kloop-mcp-path-helper.cmd"), b"@exit /b 0\r\n").unwrap();
        let input = std::env::join_paths([std::path::Path::new("."), &bin]).unwrap();
        let expected = std::env::join_paths([&bin]).unwrap();
        let env = BTreeMap::from([
            ("Path".to_owned(), input.into_string().unwrap()),
            ("PATHEXT".to_owned(), ".CMD".to_owned()),
            (
                "KLOOP_EXPECTED_PATH".to_owned(),
                expected.into_string().unwrap(),
            ),
        ]);
        let transport = StdioTransport::spawn(&["kloop-mcp-path-server".to_owned()], &env).unwrap();
        let mut child = transport.child.lock().unwrap().take().unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        drop(child);
        std::fs::remove_dir_all(bin).unwrap();
        assert_eq!(exit.unwrap().unwrap().code(), Some(0));
    }

    #[tokio::test]
    async fn bounded_line_rejects_oversized_frames_before_json_parsing() {
        let (mut writer, reader) = tokio::io::duplex(64);
        writer.write_all(b"12345\nnext\n").await.unwrap();
        drop(writer);
        let mut reader = BufReader::new(reader);
        let error = read_bounded_line(&mut reader, 4).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("wire limit"));
    }

    struct FailingWriter;

    impl tokio::io::AsyncWrite for FailingWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "fixture write failure",
            )))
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

    #[tokio::test]
    async fn failed_server_request_refusal_closes_transport_health() {
        use super::McpTransportFailure;
        use super::McpTransportState;
        use super::StdioTransport;
        use super::Transport;

        let (mut server_writer, client_reader) = tokio::io::duplex(4096);
        let transport = StdioTransport::over(client_reader, FailingWriter, None);
        let mut health = transport.subscribe_health().unwrap();
        server_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"roots/list\"}\n")
            .await
            .unwrap();
        health.changed().await.unwrap();
        assert_eq!(
            health.borrow_and_update().state,
            McpTransportState::Closed(McpTransportFailure::WriteFailed)
        );
    }

    #[tokio::test]
    async fn dropping_request_future_removes_pending_entry() {
        use super::StdioTransport;
        use super::Transport;
        use serde_json::json;
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::AsyncBufReadExt;

        let (client_io, server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let (server_reader, _server_writer) = tokio::io::split(server_io);
        let transport = Arc::new(StdioTransport::over(reader, writer, None));
        let request_transport = transport.clone();
        let request = tokio::spawn(async move {
            request_transport
                .request("tools/call", json!({}), Duration::from_secs(60))
                .await
        });
        let mut lines = BufReader::new(server_reader).lines();
        let _ = lines.next_line().await.unwrap().unwrap();
        assert_eq!(transport.pending.lock().unwrap().len(), 1);
        request.abort();
        let _ = request.await;
        tokio::task::yield_now().await;
        assert!(transport.pending.lock().unwrap().is_empty());
    }

    /// A request that runs out its deadline tells the server to stop, and the
    /// reason names the timeout rather than a caller interruption.
    #[tokio::test]
    async fn timed_out_request_sends_cancel_with_timeout_reason() {
        use super::CANCEL_REASON_TIMEOUT;
        use super::StdioTransport;
        use super::Transport;
        use serde_json::Value;
        use serde_json::json;
        use std::time::Duration;
        use tokio::io::AsyncBufReadExt;

        let (client_io, server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let (server_reader, _server_writer) = tokio::io::split(server_io);
        let transport = StdioTransport::over(reader, writer, None);
        let mut lines = BufReader::new(server_reader).lines();

        let error = transport
            .request("tools/call", json!({}), Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no response"), "{error:#}");

        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().expect("request line")).unwrap();
        let cancel_line = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
            .await
            .expect("cancel must not be delayed")
            .unwrap()
            .expect("cancel line");
        let cancel: Value = serde_json::from_str(&cancel_line).unwrap();
        assert_eq!(cancel["method"], "notifications/cancelled");
        assert_eq!(cancel["params"]["requestId"], request["id"]);
        assert_eq!(cancel["params"]["reason"], CANCEL_REASON_TIMEOUT);
    }

    /// A server that never reads stdin fills the pipe; the request must fail on
    /// its own deadline instead of parking forever and holding the write lock.
    #[tokio::test]
    async fn blocked_write_times_out_and_closes_the_transport() {
        use super::McpTransportFailure;
        use super::McpTransportState;
        use super::StdioTransport;
        use super::Transport;
        use serde_json::json;
        use std::time::Duration;
        use std::time::Instant;

        // The server half is split and kept, never read: the 64-byte pipe
        // buffer fills and the client's write parks inside the runtime.
        let (client_io, server_io) = tokio::io::duplex(64);
        let (reader, writer) = tokio::io::split(client_io);
        let (_server_reader, _server_writer) = tokio::io::split(server_io);
        let transport = StdioTransport::over(reader, writer, None);
        let mut health = transport.subscribe_health().unwrap();

        let started = Instant::now();
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            transport.request(
                "tools/call",
                json!({"blob": "x".repeat(64 * 1024)}),
                Duration::from_millis(100),
            ),
        )
        .await
        .expect("request must not park on a full pipe")
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2), "{error:#}");
        assert!(error.to_string().contains("mcp write"), "{error:#}");
        health.changed().await.unwrap();
        assert_eq!(
            health.borrow_and_update().state,
            McpTransportState::Closed(McpTransportFailure::WriteFailed)
        );

        // The lock is free and the transport is closed, so a later request
        // fails at once instead of queueing behind the dead write.
        let started = Instant::now();
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            transport.request("tools/list", json!({}), Duration::from_millis(100)),
        )
        .await
        .expect("a closed transport must answer immediately")
        .unwrap_err();
        assert!(error.to_string().contains("closed"), "{error:#}");
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    /// The refusal path from the reader task never waits for the write lock:
    /// while a request write holds it, the reader keeps reading instead of
    /// deadlocking against the server.
    #[tokio::test]
    async fn refusal_write_does_not_wait_for_the_write_lock() {
        use super::StdioTransport;
        use super::write_refusal;
        use serde_json::json;
        use std::time::Duration;
        use std::time::Instant;

        let (client_io, _server_io) = tokio::io::duplex(64);
        let (reader, writer) = tokio::io::split(client_io);
        let transport = StdioTransport::over(reader, writer, None);
        let _busy = transport.writer.try_lock().expect("writer is idle");

        let started = Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(1),
            write_refusal(
                &transport.writer,
                &transport.health,
                &transport.pending,
                &json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32601}}),
                Duration::from_millis(50),
            ),
        )
        .await
        .expect("refusal must not block on the lock");
        assert!(outcome.is_none());
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    /// A writer that accepts a few bytes once and then never makes progress:
    /// the cancelled `write_all` has already left a partial frame in the pipe.
    struct PartialThenStall {
        wrote: bool,
    }

    impl tokio::io::AsyncWrite for PartialThenStall {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self.wrote {
                return std::task::Poll::Pending;
            }
            self.wrote = true;
            std::task::Poll::Ready(Ok(buf.len().min(8)))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A stalled refusal write must report failure so the caller closes the
    /// link: its prefix is already on the wire and the next message would be
    /// appended to an unfinished frame.
    #[tokio::test]
    async fn stalled_refusal_write_reports_failure_instead_of_continuing() {
        use super::McpTransportFailure;
        use super::McpTransportState;
        use super::write_refusal;
        use serde_json::json;
        use std::sync::Arc;
        use std::time::Duration;

        let writer: super::SharedWriter =
            Arc::new(tokio::sync::Mutex::new(Box::new(PartialThenStall {
                wrote: false,
            })));
        let (health, _) = tokio::sync::watch::channel(super::McpTransportHealth::healthy());
        let pending = super::Pending::default();
        let outcome = write_refusal(
            &writer,
            &health,
            &pending,
            &json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32601}}),
            Duration::from_millis(50),
        )
        .await
        .expect("the lock is free");
        let error = outcome.expect_err("a stalled write must not report success");
        assert!(error.to_string().contains("partial frame"), "{error:#}");
        assert_eq!(
            health.borrow().state,
            McpTransportState::Closed(McpTransportFailure::WriteFailed),
            "the refusal must close the link before its lock is released"
        );
    }

    /// Succeeds the first frame outright, then refuses every later write.
    struct FirstWriteThenFail {
        writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl tokio::io::AsyncWrite for FirstWriteThenFail {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if self
                .writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                std::task::Poll::Ready(Ok(buf.len()))
            } else {
                std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "fixture write failure",
                )))
            }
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

    /// A cancellation notice that cannot be written may have left its prefix
    /// on the wire; the transport closes instead of leaving the writer usable.
    #[tokio::test]
    async fn failed_cancel_write_closes_the_transport() {
        use super::McpTransportFailure;
        use super::McpTransportState;
        use super::StdioTransport;
        use super::Transport;
        use serde_json::json;
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let (client_reader, _server_writer) = tokio::io::duplex(4096);
        let writes = Arc::new(AtomicUsize::new(0));
        let transport = Arc::new(StdioTransport::over(
            client_reader,
            FirstWriteThenFail {
                writes: writes.clone(),
            },
            None,
        ));
        let request_transport = transport.clone();
        let request = tokio::spawn(async move {
            request_transport
                .request("tools/call", json!({}), Duration::from_secs(60))
                .await
        });
        for _ in 0..100 {
            if writes.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(writes.load(Ordering::SeqCst), 1, "request must be sent");
        // Let the request task finish write_all/flush and park on the reply so
        // the next write is the cancellation notice, not the request's tail.
        tokio::time::sleep(Duration::from_millis(20)).await;
        request.abort();
        let _ = request.await;

        for _ in 0..100 {
            if transport.health.borrow().is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            transport.health.borrow().state,
            McpTransportState::Closed(McpTransportFailure::WriteFailed)
        );
        assert_eq!(
            writes.load(Ordering::SeqCst),
            2,
            "the failure must be the cancellation notice, not the request write"
        );
    }

    /// A batch of interrupted calls shares one writer: each cancellation must
    /// wait its turn instead of losing to the first notice.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_cancellations_all_reach_the_server() {
        use super::StdioTransport;
        use super::Transport;
        use serde_json::Value;
        use serde_json::json;
        use std::collections::HashSet;
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::AsyncBufReadExt;

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (reader, writer) = tokio::io::split(client_io);
        let (server_reader, _server_writer) = tokio::io::split(server_io);
        let transport = Arc::new(StdioTransport::over(reader, writer, None));
        let mut lines = BufReader::new(server_reader).lines();

        let mut handles = Vec::new();
        let mut request_ids = HashSet::new();
        for name in ["a", "b", "c"] {
            let request_transport = transport.clone();
            handles.push(tokio::spawn(async move {
                request_transport
                    .request("tools/call", json!({"name": name}), Duration::from_secs(60))
                    .await
            }));
            let line = lines.next_line().await.unwrap().unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            request_ids.insert(request["id"].as_u64().unwrap());
        }
        for handle in &handles {
            handle.abort();
        }
        for handle in handles {
            let _ = handle.await;
        }

        let mut cancelled = HashSet::new();
        for _ in 0..3 {
            let line = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                .await
                .expect("every cancellation must be written")
                .unwrap()
                .expect("cancel line");
            let msg: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(msg["method"], "notifications/cancelled");
            assert!(cancelled.insert(msg["params"]["requestId"].as_u64().unwrap()));
        }
        assert_eq!(cancelled, request_ids);
    }

    /// A request abandoned while it still waits for the write lock was never
    /// sent: it must not produce a cancellation for an id the server never saw,
    /// nor close a link that is still healthy.
    #[tokio::test]
    async fn abandoning_a_queued_request_writes_nothing() {
        use super::StdioTransport;
        use super::Transport;
        use serde_json::json;
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::AsyncBufReadExt;

        let (client_io, server_io) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client_io);
        let (server_reader, _server_writer) = tokio::io::split(server_io);
        let transport = Arc::new(StdioTransport::over(reader, writer, None));
        let held = transport.writer.lock().await;
        let request_transport = transport.clone();
        let request = tokio::spawn(async move {
            request_transport
                .request("tools/call", json!({}), Duration::from_secs(60))
                .await
        });
        for _ in 0..100 {
            if !transport.pending.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        request.abort();
        let _ = request.await;
        drop(held);

        let mut lines = BufReader::new(server_reader).lines();
        assert!(
            tokio::time::timeout(Duration::from_millis(200), lines.next_line())
                .await
                .is_err(),
            "an abandoned queued request must not put a frame on the wire"
        );
        assert!(!transport.health.borrow().is_closed());
    }
}
