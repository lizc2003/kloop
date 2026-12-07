//! `/memory` — the human's window into project memory (plan 307).
//!
//! The model writes through the `memory` tool; this command lists what is on
//! disk, shows one entry in full, and deletes one. Changes are deliberately
//! not reflected in the running session's context: the index was frozen when
//! the session opened, so a new session (or `/clear`) is where they land.

use super::SlashResult;
use crate::config::Config;

pub const SUMMARY: &str = "list, show, or delete project memories";

const USAGE: &str = "usage: /memory [list | show <name> | delete <name>]";

pub fn run(args: &str, cfg: &Config) -> SlashResult {
    let Some(memory) = cfg.project_memory.as_ref() else {
        return SlashResult::message("project memory is unavailable in this session");
    };
    let store = memory.store();
    let mut parts = args.split_whitespace();
    let command = parts.next();
    let name = parts.next();
    let extra = parts.next();
    match (command, name, extra) {
        (None, _, _) | (Some("list"), None, None) => list(store),
        (Some("show"), Some(name), None) | (Some("read"), Some(name), None) => {
            match store.read(name) {
                Ok(Some(entry)) => SlashResult::message(format!(
                    "{} ({})\n{}\n\n{}",
                    entry.name,
                    entry.kind.as_str(),
                    entry.description,
                    entry.content
                )),
                Ok(None) => SlashResult::message(format!("no memory named '{name}'")),
                Err(error) => SlashResult::message(format!("cannot read memory: {error:#}")),
            }
        }
        (Some("delete"), Some(name), None) | (Some("forget"), Some(name), None) => {
            match store.delete(name) {
                Ok(true) => SlashResult::message(format!(
                    "deleted memory '{name}'; a new session will see the removal"
                )),
                Ok(false) => SlashResult::message(format!("no memory named '{name}'")),
                Err(error) => SlashResult::message(format!("cannot delete memory: {error:#}")),
            }
        }
        _ => SlashResult::message(USAGE),
    }
}

fn list(store: &crate::memory::MemoryStore) -> SlashResult {
    let directory = crate::paths::display_with_tilde(store.dir());
    match store.list() {
        Ok(entries) if entries.is_empty() => {
            SlashResult::message(format!("no project memories saved\nfile: {directory}"))
        }
        Ok(entries) => {
            let noun = if entries.len() == 1 {
                "entry"
            } else {
                "entries"
            };
            let mut output = format!("project memory: {} {noun}", entries.len());
            for entry in entries {
                output.push_str(&format!(
                    "\n  {}  {}  {}",
                    entry.name,
                    entry.kind.as_str(),
                    entry.description
                ));
            }
            output.push_str(&format!("\nfile: {directory}"));
            SlashResult::message(output)
        }
        Err(error) => SlashResult::message(format!("cannot list project memory: {error:#}")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::test_support::temp_dir;
    use crate::tools::testutil::TestConfig;

    fn cfg(tag: &str) -> (tempfile::TempDir, Arc<Config>) {
        let root = temp_dir(tag);
        let memory = crate::memory::ProjectMemory::open(root.path().join("memory")).unwrap();
        let mut cfg = TestConfig::new(tag).build().test_clone();
        cfg.project_memory = Some(memory);
        (root, Arc::new(cfg))
    }

    #[test]
    fn list_show_and_delete() {
        let (_root, cfg) = cfg("command-memory");
        let store = cfg.project_memory.as_ref().unwrap().store();
        store
            .write(
                "short-answers",
                "the user wants concise replies",
                crate::memory::MemoryType::User,
                "Keep answers short.",
            )
            .unwrap();

        let listed = run("", &cfg).output;
        assert!(listed.contains("project memory: 1 entry"), "{listed}");
        assert!(listed.contains("short-answers  user"), "{listed}");

        let shown = run("show short-answers", &cfg).output;
        assert!(shown.contains("short-answers (user)"), "{shown}");
        assert!(shown.contains("Keep answers short."), "{shown}");

        let deleted = run("delete short-answers", &cfg).output;
        assert!(
            deleted.contains("deleted memory 'short-answers'"),
            "{deleted}"
        );
        assert!(store.list().unwrap().is_empty());

        assert_eq!(
            run("show short-answers", &cfg).output,
            "no memory named 'short-answers'"
        );
        assert_eq!(run("frobnicate", &cfg).output, USAGE);
    }

    #[test]
    fn without_a_store_the_command_says_so() {
        let cfg = TestConfig::new("command-memory-unavailable").build();
        assert_eq!(
            run("", &cfg).output,
            "project memory is unavailable in this session"
        );
    }
}
