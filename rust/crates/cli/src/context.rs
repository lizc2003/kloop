//! Project-context gathering: environment info and the opening git snapshot.
//! Instruction-file discovery lives in `kloop_core::instructions` so the
//! startup chain and the lazy per-directory path share one implementation;
//! prompt assembly stays in `kloop_core::context` (pure functions).

use std::path::Path;

use kloop_core::context::BASE_SYSTEM;
use kloop_core::context::EnvInfo;
use kloop_core::context::GitInfo;
use kloop_core::context::INSTRUCTIONS_MAX_BYTES;
use kloop_core::context::assemble_instructions;
use kloop_core::context::assemble_system;
use kloop_core::context::utc_today;
use kloop_core::instructions::Discovered;
use kloop_core::instructions::discover_instruction_files;
use kloop_core::project::WorkspaceIdentity;

/// 按会话 cwd 组装的上下文；服务端线程共用基础正文，各自收集项目与环境。
#[derive(Clone)]
pub struct GatheredContext {
    pub system: String,
    pub instructions: Option<String>,
    /// Project memory loaded for this session (plan 307). `prepare_workspace`
    /// fills it after the session partition exists; `gather` leaves it empty.
    pub memory: Option<kloop_core::memory::ProjectMemory>,
    /// Truncation/skip notices to surface at startup.
    pub warnings: Vec<String>,
}

pub fn gather(cwd: &Path, base_system: &str, identity: &WorkspaceIdentity) -> GatheredContext {
    let global_dir = std::env::home_dir().map(|home| home.join(".kloop"));
    let git_root = identity.git_root();
    let Discovered {
        files,
        mut warnings,
    } = discover_instruction_files(cwd, global_dir.as_deref(), git_root);
    let assembled = assemble_instructions(&files, INSTRUCTIONS_MAX_BYTES);
    warnings.extend(assembled.warnings);
    let env = EnvInfo {
        cwd: cwd.display().to_string(),
        platform: std::env::consts::OS.to_string(),
        date: utc_today(),
        is_git_repo: git_root.is_some(),
    };
    let git = if git_root.is_some() {
        git_info(cwd)
    } else {
        None
    };
    GatheredContext {
        system: assemble_system(base_system, &env, git.as_ref()),
        instructions: assembled.message,
        memory: None,
        warnings,
    }
}

/// `--mock` stays hermetic: no file reads, no git commands — the same
/// hardcoded prompt as before this seam existed.
pub fn mock(cwd: &Path) -> GatheredContext {
    GatheredContext {
        system: format!("{BASE_SYSTEM} Current working directory: {}", cwd.display()),
        instructions: None,
        memory: None,
        warnings: Vec::new(),
    }
}

/// Opening git snapshot; any failing command (e.g. an empty repo without
/// commits) drops the whole block rather than injecting a partial one.
fn git_info(cwd: &Path) -> Option<GitInfo> {
    let git = |args: &[&str]| -> Option<String> {
        let mut command = kloop_core::git::read_command(cwd);
        command.args(args);
        let out = kloop_process_spawn::output_std(&mut command).ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    };
    Some(GitInfo {
        branch: kloop_core::git::branch(cwd)?,
        status: git(&["status", "--short"])?,
        recent_commits: git(&["log", "--oneline", "-n", "5"])?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unique per-test tree under the OS tempdir.
    fn test_tree(tag: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("kloop-ctx-{tag}-"))
            .tempdir()
            .expect("create a temporary directory")
    }

    fn write(dir: &Path, name: &str, content: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), content).unwrap();
    }

    /// plan 289：kloop 自己取 git 快照时不能执行仓库配置里的 `fsmonitor`
    /// （子模块配置的同一条回归在 `kloop_core::git`）。
    #[test]
    fn git_info_does_not_run_the_repository_fsmonitor() {
        use std::io::Write as _;

        let base = test_tree("fsmonitor");
        let root = base.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let status = kloop_core::git::hermetic_command(&root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "--allow-empty", "-qm", "base"]);

        let marker = base.path().join("marker");
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join(".git").join("config"))
            .unwrap();
        writeln!(
            config,
            "\n[core]\n\tfsmonitor = touch {}\n",
            marker.display()
        )
        .unwrap();
        drop(config);

        let info = git_info(&root).expect("opening snapshot");
        assert!(info.status.is_empty(), "{:?}", info.status);
        assert!(!marker.exists(), "git_info ran the repository fsmonitor");
    }

    #[test]
    fn gather_takes_the_git_root_from_the_resolved_identity() {
        let base = test_tree("git-root");
        let root = base.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let status = kloop_core::git::hermetic_command(&root)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        git(&["commit", "--allow-empty", "-qm", "base"]);
        write(&root, "AGENTS.md", "root rules");
        let cwd = root.join("deep").join("dir");
        std::fs::create_dir_all(&cwd).unwrap();
        write(&cwd, "AGENTS.md", "leaf rules");

        let identity = WorkspaceIdentity::resolve(&cwd);
        assert_eq!(
            identity.git_root(),
            Some(std::fs::canonicalize(&root).unwrap().as_path())
        );
        let gathered = gather(&cwd, "base", &identity);
        let instructions = gathered.instructions.expect("instructions from the chain");
        assert!(instructions.contains("root rules"));
        assert!(instructions.contains("leaf rules"));
        assert!(gathered.system.contains("- Is a git repository: true"));
        assert!(gathered.system.contains("Current branch: main"));
    }
}
