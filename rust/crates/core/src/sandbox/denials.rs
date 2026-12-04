//! 沙箱拒绝的系统日志证据（plan 283 阶段 2a）。
//!
//! macOS 内核把每次沙箱拒绝写进统一日志：`Sandbox: touch(123) deny(1) file-write-create /path`。
//! profile 里每条 deny 都带上本次调用的标记（`(with message "kloop-deny-…")`），标记出现在事件
//! 正文第二行，`log stream` 按它过滤，就只收到这一次调用的拒绝——不必跟踪进程树，并发调用也
//! 不会串。这些事件不落盘（`log show` 查不到，带 `--info --debug` 也一样），只能在命令运行时接；
//! `log stream` 约 6 ms 输出第一行，以它为就绪信号，就绪后才启动命令。
//!
//! 输出里的关键字只能猜：测试名里的 `sandbox`、`getaddrinfo` 会被当成拒绝，`touch` 的拒绝
//! 认不出是写。事件给的是操作和确切路径，阶段 2b 的“可写某目录”授权要的正是这个路径。

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use indexmap::IndexSet;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, Lines};

use super::DenialKind;
use super::SandboxDenial;
use super::WriteDenial;

/// How long `log stream` gets to print its first line before the call goes
/// ahead without it (and falls back to reading its output).
const READY_TIMEOUT: Duration = Duration::from_millis(500);

/// Measured delivery is under a millisecond; this only covers a busy machine.
const DELIVERY_GRACE: Duration = Duration::from_millis(50);

// 目录提议必须覆盖整批拒绝。超过上限后只保留拒绝类型和首条证据。
const MAX_WRITE_DENIALS: usize = 256;

/// A fresh per-call marker for the profile's deny rules. Base58, so it needs no
/// quoting inside an SBPL string or a log predicate.
pub(crate) fn fresh_tag() -> Option<String> {
    crate::resource_id::fresh("kloop-deny-").ok()
}

/// One sandbox refusal the kernel logged for this call.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LoggedDenial {
    /// The sandbox operation, e.g. `file-write-create`, `network-outbound`.
    operation: String,
    /// What it was refused on: a path, a socket, a sysctl name. May be empty.
    target: String,
}

impl LoggedDenial {
    /// `Sandbox: touch(123) deny(1) file-write-create /path` — the first line
    /// of the event; the second is the call's marker.
    fn parse(message: &str) -> Option<Self> {
        let line = message.lines().next()?;
        let rest = line.strip_prefix("Sandbox: ")?;
        let (_, after) = rest.split_once(") deny(")?;
        let (_, refusal) = after.split_once(") ")?;
        let (operation, target) = refusal.split_once(' ').unwrap_or((refusal, ""));
        Some(Self {
            operation: operation.to_string(),
            target: target.to_string(),
        })
    }

    fn from_ndjson(line: &str) -> Option<Self> {
        let event: serde_json::Value = serde_json::from_str(line).ok()?;
        Self::parse(event["eventMessage"].as_str()?)
    }

    fn evidence(&self) -> String {
        if self.target.is_empty() {
            self.operation.clone()
        } else {
            format!("{} {}", self.operation, self.target)
        }
    }
}

/// 跳过进程启动产生的拒绝噪声。写优先于网络，网络优先于受保护路径的读。
async fn collect_denials(mut lines: Lines<impl AsyncBufRead + Unpin>) -> Option<SandboxDenial> {
    let mut writes = IndexSet::new();
    let mut write_evidence = None;
    let mut network_evidence = None;
    let mut read_evidence = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let Some(denial) = LoggedDenial::from_ndjson(&line) else {
            continue;
        };
        if denial.operation.starts_with("file-write") && !denial.target.starts_with("/dev/") {
            let first =
                write_evidence.get_or_insert_with(|| super::clip_evidence(&denial.evidence()));
            writes.insert(WriteDenial {
                operation: denial.operation,
                path: PathBuf::from(denial.target),
            });
            if writes.len() > MAX_WRITE_DENIALS {
                return Some(SandboxDenial {
                    kind: DenialKind::Write,
                    evidence: super::clip_evidence(&format!(
                        "More than {MAX_WRITE_DENIALS} distinct write denials. First refusal was {first}"
                    )),
                    writes: Vec::new(),
                });
            }
        } else if denial.operation.starts_with("network-") {
            network_evidence.get_or_insert_with(|| super::clip_evidence(&denial.evidence()));
        } else if denial.operation.starts_with("file-read") {
            read_evidence.get_or_insert_with(|| super::clip_evidence(&denial.evidence()));
        }
    }
    let (kind, evidence) = match (write_evidence, network_evidence, read_evidence) {
        (Some(evidence), _, _) => (DenialKind::Write, evidence),
        (None, Some(evidence), _) => (DenialKind::Network, evidence),
        (None, None, Some(evidence)) => (DenialKind::Read, evidence),
        (None, None, None) => return None,
    };
    Some(SandboxDenial {
        kind,
        evidence,
        writes: writes.into_iter().collect(),
    })
}

/// A `log stream` subscribed to one call's marker.
pub(crate) struct DenialWatch {
    child: tokio::process::Child,
    evidence: tokio::task::JoinHandle<Option<SandboxDenial>>,
}

impl DenialWatch {
    /// `None` when there is no log to watch (another platform, a missing or
    /// refused `log`, no first line in time); the caller then judges the output.
    pub(crate) async fn start(tag: &str) -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        // Absolute, like `sandbox-exec`: PATH must not choose the witness.
        let mut child = tokio::process::Command::new("/usr/bin/log")
            .args([
                "stream",
                "--style",
                "ndjson",
                "--predicate",
                &format!("eventMessage CONTAINS \"{tag}\""),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut reader = tokio::io::BufReader::new(child.stdout.take()?).lines();
        // The "Filtering the log data using …" line: subscribed from here on.
        tokio::time::timeout(READY_TIMEOUT, reader.next_line())
            .await
            .ok()?
            .ok()??;
        let evidence = tokio::spawn(collect_denials(reader));
        Some(Self { child, evidence })
    }

    pub(crate) async fn finish(mut self) -> Option<SandboxDenial> {
        tokio::time::sleep(DELIVERY_GRACE).await;
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
        self.evidence.await.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, BufReader};

    fn logged(message: &str) -> LoggedDenial {
        LoggedDenial::parse(message).expect(message)
    }

    fn event(message: &str) -> String {
        format!("{}\n", serde_json::json!({ "eventMessage": message }))
    }

    async fn collect_events(events: &str) -> Option<SandboxDenial> {
        collect_denials(BufReader::new(events.as_bytes()).lines()).await
    }

    /// The event's own shape, marker line included (measured on Darwin 25.4).
    #[test]
    fn parses_the_kernel_refusal_line() {
        assert_eq!(
            logged(
                "Sandbox: touch(21032) deny(1) file-write-create /Users/me/a b.txt\nkloop-deny-x"
            ),
            LoggedDenial {
                operation: "file-write-create".into(),
                target: "/Users/me/a b.txt".into(),
            }
        );
        assert_eq!(
            logged("Sandbox: sandbox-exec(65761) deny(1) forbidden-sandbox-reinit"),
            LoggedDenial {
                operation: "forbidden-sandbox-reinit".into(),
                target: String::new(),
            }
        );
        assert_eq!(LoggedDenial::parse("kloop-deny-x"), None);
    }

    /// Startup noise every process logs is no denial; a write outside `/dev`
    /// wins over the network, which wins over a read, and every written path is
    /// kept for the directory grant.
    #[tokio::test]
    async fn classifies_what_the_command_was_stopped_from_doing() {
        let noise = [
            "Sandbox: zsh(1) deny(1) sysctl-read kern.bootargs",
            "Sandbox: zsh(1) deny(1) file-write-data /dev/dtracehelper",
            "Sandbox: zsh(1) deny(1) file-write-data /dev/tty",
            "Sandbox: zsh(1) deny(1) mach-lookup com.apple.logd",
        ]
        .map(event)
        .concat();
        assert_eq!(collect_events(&noise).await, None);

        let mut events = noise;
        events.push_str(&event(
            "Sandbox: cat(4) deny(1) file-read-data /Users/me/.ssh/id_ed25519",
        ));
        assert_eq!(
            collect_events(&events).await,
            Some(SandboxDenial {
                kind: DenialKind::Read,
                evidence: "file-read-data /Users/me/.ssh/id_ed25519".into(),
                writes: Vec::new(),
            })
        );
        events.push_str(&event(
            "Sandbox: curl(2) deny(1) network-outbound /private/var/run/mDNSResponder",
        ));
        assert_eq!(
            collect_events(&events).await,
            Some(SandboxDenial {
                kind: DenialKind::Network,
                evidence: "network-outbound /private/var/run/mDNSResponder".into(),
                writes: Vec::new(),
            })
        );
        events.push_str(
            &[
                "Sandbox: cp(3) deny(1) file-write-create /opt/out/a",
                "Sandbox: cp(3) deny(1) file-write-data /opt/out/b",
                "Sandbox: cp(3) deny(1) file-write-unlink /opt/out/b",
                "Sandbox: cp(3) deny(1) file-write-create /opt/out/a",
                "Sandbox: cp(3) deny(1) file-write-data",
            ]
            .map(event)
            .concat(),
        );
        assert_eq!(
            collect_events(&events).await,
            Some(SandboxDenial {
                kind: DenialKind::Write,
                evidence: "file-write-create /opt/out/a".into(),
                writes: vec![
                    WriteDenial {
                        operation: "file-write-create".into(),
                        path: "/opt/out/a".into()
                    },
                    WriteDenial {
                        operation: "file-write-data".into(),
                        path: "/opt/out/b".into()
                    },
                    WriteDenial {
                        operation: "file-write-unlink".into(),
                        path: "/opt/out/b".into()
                    },
                    WriteDenial {
                        operation: "file-write-data".into(),
                        path: PathBuf::new()
                    },
                ],
            })
        );
    }

    #[tokio::test]
    async fn returns_complete_write_evidence_at_the_limit() {
        let writes: Vec<_> = (0..MAX_WRITE_DENIALS)
            .map(|index| WriteDenial {
                operation: "file-write-unlink".into(),
                path: format!("/opt/out/{index}").into(),
            })
            .collect();
        let mut events = String::new();
        for write in &writes {
            let path = write.path.display();
            events.push_str(&event(&format!(
                "Sandbox: rm(3) deny(1) file-write-unlink {path}"
            )));
            events.push_str(&event(
                "Sandbox: rm(3) deny(1) file-write-unlink /opt/out/./0",
            ));
        }
        assert_eq!(
            collect_events(&events).await,
            Some(SandboxDenial {
                kind: DenialKind::Write,
                evidence: "file-write-unlink /opt/out/0".into(),
                writes,
            })
        );
    }

    #[tokio::test]
    async fn stops_reading_a_flood_before_eof_and_discards_partial_paths() {
        let mut events = String::new();
        for index in 0..=MAX_WRITE_DENIALS {
            events.push_str(&event(&format!(
                "Sandbox: rm(3) deny(1) file-write-unlink /opt/out/{index}"
            )));
        }
        let (mut writer, reader) = tokio::io::duplex(events.len());
        writer.write_all(events.as_bytes()).await.unwrap();
        let denial = tokio::time::timeout(
            Duration::from_secs(5),
            collect_denials(BufReader::new(reader).lines()),
        )
        .await
        .expect("写端仍打开，超过上限后应直接给出结果");
        assert_eq!(
            denial,
            Some(SandboxDenial {
                kind: DenialKind::Write,
                evidence: format!(
                    "More than {MAX_WRITE_DENIALS} distinct write denials. First refusal was file-write-unlink /opt/out/0"
                ),
                writes: Vec::new(),
            })
        );
    }
}
