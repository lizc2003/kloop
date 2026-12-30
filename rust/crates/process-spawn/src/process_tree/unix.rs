use std::io;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context as _;

use super::ProcessExit;
use super::ProcessPipe;
use super::ProcessSpec;
use super::ProcessStdio;
use super::ProcessWriter;

#[derive(Clone)]
pub(super) struct Killer {
    tree: Arc<Tree>,
}

struct Tree {
    pid: u32,
    terminated: AtomicBool,
}

pub(super) struct Child {
    child: tokio::process::Child,
    killer: Killer,
    stdin: Option<ProcessWriter>,
    stdout: Option<ProcessPipe>,
    stderr: Option<ProcessPipe>,
}

pub(super) fn spawn(spec: ProcessSpec) -> io::Result<Child> {
    if spec.cancel.as_ref().is_some_and(|cancelled| cancelled()) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "process creation cancelled",
        ));
    }
    let mut command = tokio::process::Command::new(&spec.executable);
    command
        .args(spec.args)
        .current_dir(spec.cwd)
        .kill_on_drop(true);
    for (name, value) in spec.env_add {
        command.env(name, value);
    }
    for name in spec.env_remove {
        command.env_remove(name);
    }
    command
        .stdin(to_stdio(spec.stdin)?)
        .stdout(to_stdio(spec.stdout)?)
        .stderr(to_stdio(spec.stderr)?);
    command.process_group(0);

    let mut child = command.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("spawned process has no pid"))?;
    let stdin = child
        .stdin
        .take()
        .map(|pipe| Box::pin(pipe) as ProcessWriter);
    let stdout = child
        .stdout
        .take()
        .map(|pipe| Box::pin(pipe) as ProcessPipe);
    let stderr = child
        .stderr
        .take()
        .map(|pipe| Box::pin(pipe) as ProcessPipe);
    Ok(Child {
        child,
        killer: Killer {
            tree: Arc::new(Tree {
                pid,
                terminated: AtomicBool::new(false),
            }),
        },
        stdin,
        stdout,
        stderr,
    })
}

fn to_stdio(stdio: ProcessStdio) -> io::Result<Stdio> {
    Ok(match stdio {
        ProcessStdio::Null => Stdio::null(),
        ProcessStdio::Pipe => Stdio::piped(),
        ProcessStdio::File(file) => Stdio::from(file),
    })
}

impl Child {
    pub(super) fn take_stdin(&mut self) -> Option<ProcessWriter> {
        self.stdin.take()
    }

    pub(super) fn take_stdout(&mut self) -> Option<ProcessPipe> {
        self.stdout.take()
    }

    pub(super) fn take_stderr(&mut self) -> Option<ProcessPipe> {
        self.stderr.take()
    }

    pub(super) fn killer(&self) -> Killer {
        self.killer.clone()
    }

    pub(super) async fn wait(&mut self) -> io::Result<ProcessExit> {
        let status = self.child.wait().await?;
        Ok(ProcessExit {
            code: status.code(),
            success: status.success(),
        })
    }

    pub(super) async fn cleanup_after_exit(&mut self, timeout: Duration) -> io::Result<()> {
        wait_tree_empty(&self.killer, timeout).await
    }

    pub(super) async fn terminate_and_wait(
        &mut self,
        timeout: Duration,
    ) -> io::Result<ProcessExit> {
        // Neither result decides anything: the root is reaped and the group seen
        // empty below, or this fails there.
        let _ = self.killer.terminate();
        let _ = self.child.start_kill();
        let status = tokio::time::timeout(timeout, self.wait())
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "timed out reaping process root")
            })??;
        wait_tree_empty(&self.killer, timeout).await?;
        Ok(status)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.killer.terminate();
        let _ = self.child.start_kill();
    }
}

impl Killer {
    pub(super) fn terminate(&self) -> io::Result<()> {
        if self.tree.terminated.load(Ordering::Acquire) {
            return Ok(());
        }
        match self.kill_group()? {
            Ok(()) | Err(rustix::io::Errno::SRCH) => {
                self.tree.terminated.store(true, Ordering::Release);
                Ok(())
            }
            Err(rustix::io::Errno::PERM) if self.tree.terminated.load(Ordering::Acquire) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn kill_group(&self) -> io::Result<Result<(), rustix::io::Errno>> {
        let pid = rustix::process::Pid::from_raw(self.tree.pid as _)
            .context("process group id must be non-zero")
            .map_err(io::Error::other)?;
        Ok(rustix::process::kill_process_group(
            pid,
            rustix::process::Signal::KILL,
        ))
    }

    pub(super) fn is_alive(&self) -> io::Result<bool> {
        let pid = rustix::process::Pid::from_raw(self.tree.pid as _)
            .context("process group id must be non-zero")
            .map_err(io::Error::other)?;
        match rustix::process::test_kill_process_group(pid) {
            Ok(()) | Err(rustix::io::Errno::PERM) => Ok(true),
            Err(rustix::io::Errno::SRCH) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

/// One signal is not enough: a child being forked while it is delivered joins
/// the group without receiving it. So whatever is still there is killed again
/// until the group is empty. What that signal returns does not matter, since the
/// next poll looks for itself: macOS answers EPERM for a group whose members have
/// all exited but are not reaped yet.
async fn wait_tree_empty(killer: &Killer, timeout: Duration) -> io::Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let still_running = || {
        let alive = killer.is_alive()?;
        if alive {
            let _ = killer.kill_group()?;
        }
        Ok(alive)
    };
    if !super::wait_until_clear(deadline, still_running).await? {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("process group {} did not exit", killer.tree.pid),
        ));
    }
    killer.tree.terminated.store(true, Ordering::Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncBufReadExt;

    use super::*;

    /// A child forked while the group is being signalled can miss the signal.
    /// Marking the group as already signalled leaves the same state behind
    /// without the race: a dead root and a member nobody has killed.
    #[tokio::test]
    async fn a_member_that_missed_the_signal_is_killed_while_waiting() {
        let mut spec = ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.args = vec!["-c".into(), "sleep 30 & echo ready; wait".into()];
        spec.stdout = ProcessStdio::Pipe;
        let mut child = spawn(spec).unwrap();
        let mut ready = String::new();
        tokio::io::BufReader::new(child.take_stdout().unwrap())
            .read_line(&mut ready)
            .await
            .unwrap();
        assert_eq!(ready, "ready\n");
        let killer = child.killer();
        killer.tree.terminated.store(true, Ordering::Release);

        child
            .terminate_and_wait(Duration::from_secs(5))
            .await
            .unwrap();
        assert!(!killer.is_alive().unwrap());
    }

    /// A member that has exited but is not reaped yet is no failure to clean up.
    #[tokio::test]
    async fn a_member_waiting_to_be_reaped_does_not_fail_the_cleanup() {
        let mut spec = ProcessSpec::new("/bin/sh", std::env::current_dir().unwrap());
        spec.args = vec!["-c".into(), "read line".into()];
        spec.stdin = ProcessStdio::Pipe;
        let mut child = spawn(spec).unwrap();
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        std::os::unix::process::CommandExt::process_group(
            &mut command,
            child.killer().tree.pid as i32,
        );
        let mut member = command.spawn().unwrap();
        drop(child.take_stdin());
        child.wait().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(child.killer().is_alive().unwrap(), "the member is a zombie");

        let reaper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            member.wait().unwrap()
        });
        child
            .cleanup_after_exit(Duration::from_secs(5))
            .await
            .unwrap();
        reaper.join().unwrap();
    }
}
