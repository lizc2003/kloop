//! Discovery of `AGENTS.md` instruction files, and the lazy per-directory
//! loading a file tool performs when it touches a path below the startup chain.
//!
//! The same discovery code serves both callers: startup assembles the chain
//! from the git root down to cwd, while [`discover_subdirectory_instructions`]
//! walks from an accessed file's directory back to that same boundary. The
//! safety rules are therefore literally shared: canonical paths, a boundary
//! check on the resolved target, regular files only, bounded reads, and the
//! same `@import` expansion.

use std::collections::HashSet;
use std::io::Read as _;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use kloop_protocol::ContentBlock;
use kloop_protocol::Message;
use kloop_protocol::SubdirectoryInstruction;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::context::INSTRUCTIONS_MAX_BYTES;
use crate::context::InstructionFile;
use crate::context::InstructionScope;

/// One instruction file per project directory.
const INSTRUCTION_FILE_NAME: &str = "AGENTS.md";
/// Private, gitignored per-directory override; startup loads it last, so it wins.
const LOCAL_INSTRUCTION_FILE_NAME: &str = "AGENTS.local.md";
/// Modular rule fragments, loaded per directory (`<dir>/.kloop/rules/*.md`).
const RULES_DIR: [&str; 2] = [".kloop", "rules"];
/// Cap on `@import` recursion; matches cc's MAX_INCLUDE_DEPTH. A file at this
/// depth is skipped, so a chain loads depths 0..MAX (MAX files deep).
const MAX_INCLUDE_DEPTH: usize = 5;

/// Files larger than this are read only this far; the startup assembly then
/// truncates to its own budget and its warnings still fire (the extra byte is
/// what tells it the file was bigger).
const MAX_INSTRUCTION_FILE_BYTES: usize = INSTRUCTIONS_MAX_BYTES + 1;

/// Per-access budget for lazily attached subdirectory instructions.
pub const SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES: usize = 8 * 1024;
/// Session budget for all lazily attached subdirectory instructions currently
/// present in history. Compaction drops attachments, which frees the budget.
pub const SUBDIRECTORY_INSTRUCTIONS_SESSION_MAX_BYTES: usize = 32 * 1024;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);
// 超时只能结束等待，阻塞池的名额要跟着实际文件读取走。
static DISCOVERY_SLOTS: Semaphore = Semaphore::const_new(4);

const ATTACHMENT_OPEN: &str = "<subdirectory-instructions dir=\"";
const ATTACHMENT_CLOSE: &str = "</subdirectory-instructions>";
const TRUNCATION_MARKER: &str = "…[truncated to fit the subdirectory-instructions budget]";

/// Result of instruction-file discovery: the ordered files plus human-readable
/// notices (missing/skipped imports and boundary violations).
pub struct Discovered {
    pub files: Vec<InstructionFile>,
    pub warnings: Vec<String>,
}

/// Global layer first, then the chain of directories from the git root down
/// to cwd — closest to cwd last, where instructions carry the most weight.
/// Within each project directory the order is: main file (AGENTS.md),
/// then `.kloop/rules/*.md`, then the local override — local last so it wins.
/// Every file's `@import` references are expanded in place. Missing top-level
/// files are simply absent; a missing *imported* file is a warning, not an
/// error.
pub fn discover_instruction_files(
    cwd: &Path,
    global_dir: Option<&Path>,
    git_root: Option<&Path>,
) -> Discovered {
    // External-import boundary: project/local files may only import from within
    // the git root (or cwd without one). Global files import from anywhere.
    let boundary_src = git_root.unwrap_or(cwd);
    let boundary = canonical_or_lexical(boundary_src);
    let mut d = Discovery {
        files: Vec::new(),
        warnings: Vec::new(),
        processed: HashSet::new(),
        boundary,
        home: std::env::home_dir(),
    };
    if let Some(dir) = global_dir {
        d.add_main_file(dir, InstructionScope::Global);
    }
    for dir in project_dirs(cwd, git_root) {
        d.add_main_file(&dir, InstructionScope::Project);
        d.add_rules_dir(&dir);
        d.add_local_file(&dir);
    }
    Discovered {
        files: d.files,
        warnings: d.warnings,
    }
}

/// Discovery state threaded through the directory walk and `@import` recursion:
/// `processed` dedups files (and breaks import cycles) across the whole walk.
struct Discovery {
    files: Vec<InstructionFile>,
    warnings: Vec<String>,
    /// Canonical paths already loaded — shared by top-level files and imports.
    processed: HashSet<PathBuf>,
    /// Canonical git root (or cwd); a project/local file that resolves outside
    /// it is skipped — symlinks included, since the check runs on the canonical
    /// target.
    boundary: PathBuf,
    home: Option<PathBuf>,
}

impl Discovery {
    /// Main instruction file for a directory, expanded.
    fn add_main_file(&mut self, dir: &Path, scope: InstructionScope) {
        self.expand(&dir.join(INSTRUCTION_FILE_NAME), scope, 0, false);
    }

    /// Private override for a directory, expanded.
    fn add_local_file(&mut self, dir: &Path) {
        self.expand(
            &dir.join(LOCAL_INSTRUCTION_FILE_NAME),
            InstructionScope::Local,
            0,
            false,
        );
    }

    /// Every `*.md` in `<dir>/.kloop/rules/`, sorted for a stable order.
    fn add_rules_dir(&mut self, dir: &Path) {
        let rules = RULES_DIR
            .iter()
            .fold(dir.to_path_buf(), |p, seg| p.join(seg));
        let Ok(entries) = std::fs::read_dir(&rules) else {
            return; // no rules dir is the norm
        };
        let mut md: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "md"))
            .collect();
        md.sort();
        for path in md {
            self.expand(&path, InstructionScope::Project, 0, false);
        }
    }

    /// Read `path`, push it, and recursively expand its `@import` references.
    /// Returns whether a non-empty file was loaded. `warn_missing` is set only
    /// for imports that look file-like (so a missing top-level file, or a prose
    /// `@mention`, stays silent, while a typo'd `@./file.md` warns).
    ///
    /// Project/local files are checked against the canonical project boundary
    /// *after* resolving symlinks: a repo can check in `AGENTS.md -> ~/.ssh/…`
    /// and the bytes read here bypass the sandbox's private-state denial, so
    /// what counts is where the file actually lives, not how it was named.
    fn expand(
        &mut self,
        path: &Path,
        scope: InstructionScope,
        depth: usize,
        warn_missing: bool,
    ) -> bool {
        if depth >= MAX_INCLUDE_DEPTH {
            return false;
        }
        // Canonicalize to resolve symlinks and give a stable dedup key; failure
        // means the file is absent (or unreadable).
        let canon = match std::fs::canonicalize(path) {
            Ok(c) => c,
            Err(_) => {
                if warn_missing {
                    self.warnings.push(format!(
                        "instruction import not found, skipped: {}",
                        path.display()
                    ));
                }
                return false;
            }
        };
        if scope != InstructionScope::Global && !canon.starts_with(&self.boundary) {
            self.warnings.push(format!(
                "instruction file outside the project, skipped: {}",
                path.display()
            ));
            return false;
        }
        if scope != InstructionScope::Global
            && (crate::permissions::path_is_sensitive_read(path)
                || crate::permissions::path_is_sensitive_read(&canon))
        {
            self.warnings.push(format!(
                "instruction file is a sensitive path, skipped: {}",
                path.display()
            ));
            return false;
        }
        if !self.processed.insert(canon.clone()) {
            return false; // already loaded, or an import cycle
        }
        let Some(content) = read_instruction_file(path, &canon) else {
            return false;
        };
        if content.trim().is_empty() {
            return false;
        }
        self.files.push(InstructionFile {
            path: path.display().to_string(),
            scope,
            content: content.clone(),
        });
        // Imports resolve relative to the (canonical) directory of this file, so
        // their content lands after this file's — an import refines its parent.
        let base = canon.parent().unwrap_or(&canon).to_path_buf();
        for spec in extract_imports(&content) {
            let Some(resolved) = self.resolve_import(&spec, &base) else {
                continue;
            };
            // A spec with a path separator or extension is a real file
            // reference; a bare word is likely prose — don't warn if it misses.
            let warn = spec.contains('/') || spec.contains('.');
            self.expand(&resolved, scope, depth + 1, warn);
        }
        true
    }

    /// Resolve an `@import` spec against the importing file's directory.
    /// Supports `@./rel`, `@../rel`, `@~/home`, `@/abs`, and bare `@rel`.
    fn resolve_import(&self, spec: &str, base: &Path) -> Option<PathBuf> {
        let raw = if spec.starts_with("~/") {
            let home = self.home.as_deref()?;
            crate::paths::expand_tilde(spec, Some(home))
        } else if spec.starts_with('/') {
            PathBuf::from(spec)
        } else {
            base.join(spec)
        };
        Some(crate::paths::lexically_normalize(base, &raw))
    }
}

fn read_instruction_file(path: &Path, canonical: &Path) -> Option<String> {
    let file =
        crate::tools::open_bound_read_target(path, canonical, &path.to_string_lossy()).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_INSTRUCTION_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    match String::from_utf8(bytes) {
        Ok(content) => Some(content),
        // A bounded read can split a multibyte character at the cap. That is
        // the only incomplete-tail case we accept; genuinely invalid UTF-8
        // still skips the file, as the unbounded read did before.
        Err(error)
            if error.utf8_error().error_len().is_none()
                && error.as_bytes().len() > MAX_INSTRUCTION_FILE_BYTES =>
        {
            let valid = error.utf8_error().valid_up_to();
            std::str::from_utf8(&error.as_bytes()[..valid])
                .ok()
                .map(str::to_string)
        }
        Err(_) => None,
    }
}

/// Collect `@import` targets from instruction text. A token counts only when
/// `@` sits at a line start or after whitespace (so `a@b.com` is not an
/// import) and points at a plausible path; fenced code blocks are skipped.
fn extract_imports(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fence: Option<&str> = None;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        // split_whitespace tokens starting with '@' are exactly the ones with
        // '@' at a line start or after whitespace.
        for token in line.split_whitespace() {
            if let Some(rest) = token.strip_prefix('@') {
                let spec = rest.split('#').next().unwrap_or(rest); // drop #fragment
                if is_valid_import_spec(spec) {
                    out.push(spec.to_string());
                }
            }
        }
    }
    out
}

/// Mirror cc's acceptance test for an `@import` path: explicit `./`, `../`,
/// `~/`, `/` prefixes, or a bare name starting with an alnum/`.`/`_`/`-`.
fn is_valid_import_spec(spec: &str) -> bool {
    if spec.is_empty() || spec == "/" {
        return false;
    }
    if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with("~/") {
        return true;
    }
    if spec.starts_with('/') {
        return true;
    }
    let first = spec.chars().next().unwrap();
    first.is_ascii_alphanumeric() || first == '.' || first == '_' || first == '-'
}

/// Directories from the git root (inclusive) down to cwd; without a git root
/// only cwd itself is consulted — an unbounded upward walk would slurp
/// unrelated files from home or filesystem root.
fn project_dirs(cwd: &Path, git_root: Option<&Path>) -> Vec<PathBuf> {
    let Some(root) = git_root else {
        return vec![cwd.to_path_buf()];
    };
    let mut chain: Vec<PathBuf> = cwd
        .ancestors()
        .take_while(|dir| *dir != root)
        .map(Path::to_path_buf)
        .collect();
    chain.push(root.to_path_buf());
    chain.reverse();
    chain
}

/// Lazily attach the `AGENTS.md` files of directories between an accessed file
/// and the startup chain — at the end of the tool result that touched the path.
///
/// Only successful calls to the four path tools count. The loaded set and the
/// session budget both come from history, so resume, fork and compaction need
/// no extra state: a compaction that folds the attachment away makes the next
/// access load the directory again.
pub(crate) async fn discover_subdirectory_instructions(
    cwd: &Path,
    git_root: Option<&Path>,
    history: &[Message],
    calls: &[(String, String, Value)],
    results: &[ContentBlock],
    cancel: &CancellationToken,
) -> Vec<SubdirectoryInstruction> {
    let targets = match_targets(cwd, calls, results);
    if targets.is_empty() {
        return Vec::new();
    }
    let (loaded, used) = loaded_subdirectories_and_bytes(history);
    if used >= SUBDIRECTORY_INSTRUCTIONS_SESSION_MAX_BYTES {
        return Vec::new();
    }
    let cwd = cwd.to_path_buf();
    let git_root = git_root.map(Path::to_path_buf);
    run_discovery(&DISCOVERY_SLOTS, DISCOVERY_TIMEOUT, cancel, move || {
        build_attachments(&cwd, git_root.as_deref(), loaded, used, targets)
    })
    .await
}

async fn run_discovery(
    slots: &'static Semaphore,
    timeout: Duration,
    cancel: &CancellationToken,
    discover: impl FnOnce() -> Vec<SubdirectoryInstruction> + Send + 'static,
) -> Vec<SubdirectoryInstruction> {
    if cancel.is_cancelled() {
        return Vec::new();
    }
    let Ok(slot) = slots.try_acquire() else {
        return Vec::new();
    };
    let mut discovery = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        discover()
    });
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {}
        result = tokio::time::timeout(timeout, &mut discovery) => {
            if let Ok(result) = result {
                return result.unwrap_or_default();
            }
        }
    }
    discovery.abort();
    Vec::new()
}

/// Pair each successful path-tool result with the absolute path it touched.
fn match_targets(
    cwd: &Path,
    calls: &[(String, String, Value)],
    results: &[ContentBlock],
) -> Vec<Target> {
    let by_id: std::collections::HashMap<&str, (&str, &Value)> = calls
        .iter()
        .map(|(id, name, input)| (id.as_str(), (name.as_str(), input)))
        .collect();
    results
        .iter()
        .filter_map(|result| {
            let ContentBlock::ToolResult {
                tool_use_id,
                is_error,
                content,
            } = result
            else {
                return None;
            };
            if *is_error {
                return None;
            }
            let (name, input) = by_id.get(tool_use_id.as_str())?;
            let raw = match *name {
                "read_file" | "edit_file" | "write_file" => input.get("path")?.as_str()?,
                "notebook_edit" => input.get("notebook_path")?.as_str()?,
                _ => return None,
            };
            Some(Target {
                tool_use_id: tool_use_id.clone(),
                path: crate::tools::resolve_path(cwd, raw),
                base_chars: content.as_text().chars().count(),
            })
        })
        .collect()
}

fn build_attachments(
    cwd: &Path,
    git_root: Option<&Path>,
    mut loaded: HashSet<PathBuf>,
    session_used: usize,
    targets: Vec<Target>,
) -> Vec<SubdirectoryInstruction> {
    let boundary = canonical_or_lexical(git_root.unwrap_or(cwd));
    let cwd = canonical_or_lexical(cwd);
    let startup: HashSet<PathBuf> =
        project_dirs(&cwd, git_root.map(canonical_or_lexical).as_deref())
            .into_iter()
            .map(|dir| canonical_or_lexical(&dir))
            .collect();
    let mut session_used = session_used;
    let mut attachments = Vec::new();
    for target in targets {
        if session_used >= SUBDIRECTORY_INSTRUCTIONS_SESSION_MAX_BYTES {
            break;
        }
        // 已经超过单结果上限的正文会落盘，模型只收到简短预览。
        let offload_room = if target.base_chars > crate::history::OFFLOAD_CAP_CHARS {
            SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES
        } else {
            crate::history::OFFLOAD_CAP_CHARS - target.base_chars
        };
        let mut budget = SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES
            .min(SUBDIRECTORY_INSTRUCTIONS_SESSION_MAX_BYTES - session_used)
            .min(offload_room);
        let accessed = &target.path;
        let Some(file_dir) = resolve_file_dir(accessed) else {
            continue;
        };
        if !file_dir.starts_with(&boundary) {
            continue;
        }
        let mut processed = HashSet::new();
        // Reading the instruction file itself is not a reason to attach it
        // again; the tool result already carries its bytes.
        if let Ok(canon) = std::fs::canonicalize(accessed) {
            processed.insert(canon);
        }
        for dir in chain_to_boundary(&file_dir, &boundary) {
            if budget <= ATTACHMENT_OPEN.len() + ATTACHMENT_CLOSE.len() {
                break;
            }
            if startup.contains(&dir) || loaded.contains(&dir) {
                continue;
            }
            // The attachment's directory is persisted as a path. serde refuses
            // a non-UTF-8 path, which would make `History::record` disable the
            // whole session rollout. Lazy loading is best-effort, so skip such
            // a directory rather than trade the session's persistence for it.
            if !directory_is_persistable(&dir) {
                continue;
            }
            let mut discovery = Discovery {
                files: Vec::new(),
                warnings: Vec::new(),
                processed,
                boundary: boundary.clone(),
                home: std::env::home_dir(),
            };
            discovery.add_main_file(&dir, InstructionScope::Project);
            processed = discovery.processed;
            let Some(text) = render_directory(&dir, &discovery.files, budget - 1) else {
                continue;
            };
            let bytes = text.len() + 1;
            budget -= bytes;
            session_used += bytes;
            loaded.insert(dir.clone());
            attachments.push(SubdirectoryInstruction {
                tool_use_id: target.tool_use_id.clone(),
                directory: dir,
                text,
            });
        }
    }
    attachments
}

struct Target {
    tool_use_id: String,
    path: PathBuf,
    /// Chars already in the result before the attachment; the offload cap is
    /// counted in chars.
    base_chars: usize,
}

/// The directory that contains `path`. For a new file (write_file) canonicalize
/// fails, so resolve the parent instead.
fn resolve_file_dir(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon.parent().map(Path::to_path_buf);
    }
    let parent = path.parent()?;
    Some(canonical_or_lexical(parent))
}

/// Directories from the boundary (inclusive) down to `file_dir`.
fn chain_to_boundary(file_dir: &Path, boundary: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut cursor = file_dir.to_path_buf();
    loop {
        if cursor == boundary {
            chain.push(cursor);
            break;
        }
        if !cursor.starts_with(boundary) {
            return Vec::new();
        }
        chain.push(cursor.clone());
        let Some(parent) = cursor.parent() else {
            return Vec::new();
        };
        cursor = parent.to_path_buf();
    }
    chain.reverse();
    chain
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The attachment's directory is serialized into the rollout. `serde_json`
/// refuses a non-UTF-8 path, and `History::persist` treats that error as a
/// reason to turn the session's persistence off. Lazy loading is best-effort,
/// so a directory that cannot round-trip through the protocol is skipped.
fn directory_is_persistable(dir: &Path) -> bool {
    dir.to_str().is_some()
}

/// 为单个目录保留完整外框，只有实际写入的目录参与历史去重。
fn render_directory(dir: &Path, files: &[InstructionFile], max_bytes: usize) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let mut section = format!(
        "{ATTACHMENT_OPEN}{}\">\nProject instructions for this directory:\n\n",
        dir.display()
    );
    let content_start = section.len();
    for file in files {
        let label = format!("Contents of {} (project instructions):\n\n", file.path);
        let reserved = section.len() + label.len() + 1 + ATTACHMENT_CLOSE.len();
        if reserved >= max_bytes {
            break;
        }
        let mut available = max_bytes - reserved;
        let content = file.content.trim();
        let truncated = content.len() > available;
        if truncated {
            if available <= TRUNCATION_MARKER.len() + 1 {
                break;
            }
            available -= TRUNCATION_MARKER.len() + 1;
        }
        section.push_str(&label);
        section.push_str(&content[..content.floor_char_boundary(available)]);
        section.push('\n');
        if truncated {
            section.push_str(TRUNCATION_MARKER);
            section.push('\n');
            break;
        }
    }
    if section.len() == content_start {
        return None;
    }
    section.push_str(ATTACHMENT_CLOSE);
    Some(section)
}

fn loaded_subdirectories_and_bytes(messages: &[Message]) -> (HashSet<PathBuf>, usize) {
    let mut dirs = HashSet::new();
    let mut bytes = 0;
    for attachment in messages
        .iter()
        .flat_map(|msg| &msg.subdirectory_instructions)
    {
        dirs.insert(attachment.directory.clone());
        bytes += attachment.text.len() + 1;
    }
    (dirs, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kloop_protocol::ToolResultContent;
    use serde_json::json;
    use tempfile::TempDir;

    fn test_tree(tag: &str) -> TempDir {
        tempfile::Builder::new()
            .prefix(&format!("kloop-instructions-{tag}-"))
            .tempdir()
            .expect("create a temporary directory")
    }

    fn write(dir: &Path, name: &str, content: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().expect("a file has a parent")).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn git_root(dir: &Path) {
        std::fs::create_dir_all(dir.join(".git")).unwrap();
    }

    fn tool_result(id: &str, body: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: ToolResultContent::Text(body.into()),
            is_error: false,
        }
    }

    fn read_call(id: &str, path: &str) -> (String, String, Value) {
        (id.into(), "read_file".into(), json!({"path": path}))
    }

    fn text_of(message: &Message, index: usize) -> String {
        let mut projected = message.clone();
        projected.render_subdirectory_instructions();
        let ContentBlock::ToolResult { content, .. } = &projected.content[index] else {
            panic!("expected a tool result");
        };
        content.as_text().into_owned()
    }

    #[test]
    fn chain_runs_root_to_cwd_and_ignores_dirs_above_the_git_root() {
        let base = test_tree("chain");
        write(base.path(), "AGENTS.md", "outside");
        let root = base.path().join("repo");
        git_root(&root);
        write(&root, "AGENTS.md", "root rules");
        let cwd = root.join("crates").join("core");
        write(&root.join("crates"), "AGENTS.md", "mid rules");
        write(&cwd, "AGENTS.md", "leaf rules");

        let files = discover_instruction_files(&cwd, None, Some(&root)).files;
        let contents: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["root rules", "mid rules", "leaf rules"]);
    }

    #[test]
    fn without_a_git_root_only_cwd_is_consulted() {
        let base = test_tree("no-root");
        write(base.path(), "AGENTS.md", "parent rules");
        let cwd = base.path().join("sub");
        write(&cwd, "AGENTS.md", "cwd rules");
        let files = discover_instruction_files(&cwd, None, None).files;
        let contents: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["cwd rules"]);
    }

    #[test]
    fn global_layer_comes_first() {
        let base = test_tree("global");
        let global = base.path().join("home-kloop");
        write(&global, "AGENTS.md", "global rules");
        let root = base.path().join("repo");
        git_root(&root);
        write(&root, "AGENTS.md", "root rules");

        let files = discover_instruction_files(&root, Some(&global), Some(&root)).files;
        let scoped: Vec<(InstructionScope, &str)> = files
            .iter()
            .map(|f| (f.scope, f.content.as_str()))
            .collect();
        assert_eq!(
            scoped,
            vec![
                (InstructionScope::Global, "global rules"),
                (InstructionScope::Project, "root rules"),
            ]
        );
    }

    #[test]
    fn missing_files_everywhere_is_fine() {
        let root = test_tree("empty");
        git_root(root.path());
        let files = discover_instruction_files(
            root.path(),
            Some(&root.path().join("nope")),
            Some(root.path()),
        )
        .files;
        assert!(files.is_empty());
    }

    #[test]
    fn import_expands_with_the_main_file_first() {
        let root = test_tree("import-basic");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "main rules\n@./extra.md");
        write(root.path(), "extra.md", "extra rules");
        let files = discover_instruction_files(root.path(), None, Some(root.path())).files;
        let contents: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["main rules\n@./extra.md", "extra rules"]);
        assert_eq!(files[1].scope, InstructionScope::Project);
    }

    #[test]
    fn import_depth_is_capped_at_five() {
        let root = test_tree("import-depth");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "level0\n@./a1.md");
        write(root.path(), "a1.md", "level1\n@./a2.md");
        write(root.path(), "a2.md", "level2\n@./a3.md");
        write(root.path(), "a3.md", "level3\n@./a4.md");
        write(root.path(), "a4.md", "level4\n@./a5.md");
        write(root.path(), "a5.md", "level5");
        let files = discover_instruction_files(root.path(), None, Some(root.path())).files;
        let joined: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert!(joined.iter().any(|c| c.contains("level4")));
        assert!(!joined.iter().any(|c| c.contains("level5")));
    }

    #[test]
    fn import_cycle_terminates_without_duplicating() {
        let root = test_tree("import-cycle");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "a\n@./b.md");
        write(root.path(), "b.md", "b\n@./AGENTS.md");
        let files = discover_instruction_files(root.path(), None, Some(root.path())).files;
        let contents: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["a\n@./b.md", "b\n@./AGENTS.md"]);
    }

    #[test]
    fn external_imports_are_skipped_for_project_but_allowed_for_global() {
        let base = test_tree("import-external");
        let outside = base.path().join("outside");
        write(&outside, "shared.md", "shared");
        let repo = base.path().join("repo");
        git_root(&repo);
        write(
            &repo,
            "AGENTS.md",
            &format!("proj\n@{}/shared.md", outside.display()),
        );
        let d = discover_instruction_files(&repo, None, Some(&repo));
        assert!(!d.files.iter().any(|f| f.content == "shared"));
        assert!(d.warnings.iter().any(|w| w.contains("outside the project")));

        let global = base.path().join("home-kloop");
        write(
            &global,
            "AGENTS.md",
            &format!("glob\n@{}/shared.md", outside.display()),
        );
        let d2 = discover_instruction_files(&repo, Some(&global), Some(&repo));
        assert!(d2.files.iter().any(|f| f.content == "shared"));
    }

    #[test]
    fn project_imports_cannot_read_sensitive_paths() {
        let root = test_tree("import-sensitive");
        git_root(root.path());
        write(
            root.path(),
            "AGENTS.md",
            "main\n@./.env\n@./.git/config\n@./notes.md",
        );
        write(root.path(), ".env", "TOKEN=secret");
        write(root.path(), ".git/config", "[core]\n\tsecret = 1");
        write(root.path(), "notes.md", "ordinary notes");

        let d = discover_instruction_files(root.path(), None, Some(root.path()));
        let contents: Vec<&str> = d.files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "main\n@./.env\n@./.git/config\n@./notes.md",
                "ordinary notes"
            ]
        );
        assert!(!contents.iter().any(|c| c.contains("TOKEN=secret")));
        assert!(!contents.iter().any(|c| c.contains("secret = 1")));
        assert_eq!(
            d.warnings
                .iter()
                .filter(|w| w.contains("sensitive path"))
                .count(),
            2,
            "got: {:?}",
            d.warnings
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn shared_read_binding_rejects_hardlinked_instruction_files() {
        let root = test_tree("linked-instructions");
        write(root.path(), "AGENTS.md", "ordinary rules");
        std::fs::hard_link(root.path().join("AGENTS.md"), root.path().join("copy.md")).unwrap();
        let discovered = discover_instruction_files(root.path(), None, None);
        assert!(discovered.files.is_empty());
    }

    /// A symlink is only a name: the boundary check runs on the canonical target,
    /// so every project/local entry point that resolves outside is skipped.
    #[cfg(unix)]
    #[test]
    fn symlinks_that_resolve_outside_the_project_are_skipped() {
        use std::os::unix::fs::symlink;

        let base = test_tree("symlink-outside");
        let outside = base.path().join("outside");
        write(&outside, "AGENTS.md", "outside rules");
        write(&outside, "rule.md", "outside rule");
        write(&outside, "shared.md", "outside shared");
        let root = base.path().join("repo");
        git_root(&root);
        symlink(outside.join("AGENTS.md"), root.join("AGENTS.md")).unwrap();
        std::fs::create_dir_all(root.join(".kloop").join("rules")).unwrap();
        symlink(
            outside.join("rule.md"),
            root.join(".kloop").join("rules").join("10-rule.md"),
        )
        .unwrap();
        write(&root, "AGENTS.local.md", "local\n@./link.md");
        symlink(outside.join("shared.md"), root.join("link.md")).unwrap();

        let d = discover_instruction_files(&root, None, Some(&root));
        let contents: Vec<&str> = d.files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["local\n@./link.md"]);
        assert_eq!(
            d.warnings
                .iter()
                .filter(|w| w.contains("outside the project"))
                .count(),
            3,
            "got: {:?}",
            d.warnings
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_that_stay_inside_the_project_load_normally() {
        use std::os::unix::fs::symlink;

        let root = test_tree("symlink-inside");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "main\n@./link.md");
        write(root.path(), "notes.md", "linked notes");
        symlink(root.path().join("notes.md"), root.path().join("link.md")).unwrap();

        let d = discover_instruction_files(root.path(), None, Some(root.path()));
        let contents: Vec<&str> = d.files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["main\n@./link.md", "linked notes"]);
        assert!(d.warnings.is_empty(), "got: {:?}", d.warnings);
    }

    #[test]
    fn missing_import_warns_but_does_not_crash() {
        let root = test_tree("import-missing");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "main\n@./nope.md");
        let d = discover_instruction_files(root.path(), None, Some(root.path()));
        assert_eq!(d.files.len(), 1);
        assert!(
            d.warnings
                .iter()
                .any(|w| w.contains("not found") && w.contains("nope.md"))
        );
    }

    #[test]
    fn prose_at_mention_does_not_warn() {
        let root = test_tree("import-prose");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "ping @someone before merging");
        let d = discover_instruction_files(root.path(), None, Some(root.path()));
        assert_eq!(d.files.len(), 1);
        assert!(d.warnings.is_empty());
    }

    #[test]
    fn imports_inside_fenced_code_blocks_are_ignored() {
        let root = test_tree("import-fence");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "main\n```\n@./secret.md\n```\n");
        write(root.path(), "secret.md", "secret");
        let d = discover_instruction_files(root.path(), None, Some(root.path()));
        assert!(!d.files.iter().any(|f| f.content == "secret"));
        assert!(d.warnings.is_empty());
    }

    #[test]
    fn rules_dir_files_are_loaded_sorted_after_the_main_file() {
        let root = test_tree("rules");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "main");
        let rules = root.path().join(".kloop").join("rules");
        write(&rules, "20-style.md", "style");
        write(&rules, "10-testing.md", "testing");
        write(&rules, "notes.txt", "ignored");
        let files = discover_instruction_files(root.path(), None, Some(root.path())).files;
        let contents: Vec<&str> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, vec!["main", "testing", "style"]);
    }

    #[test]
    fn local_override_is_loaded_last_and_scoped_local() {
        let root = test_tree("local");
        git_root(root.path());
        write(root.path(), "AGENTS.md", "shared");
        write(root.path(), "AGENTS.local.md", "private");
        let files = discover_instruction_files(root.path(), None, Some(root.path())).files;
        let scoped: Vec<(InstructionScope, &str)> = files
            .iter()
            .map(|f| (f.scope, f.content.as_str()))
            .collect();
        assert_eq!(
            scoped,
            vec![
                (InstructionScope::Project, "shared"),
                (InstructionScope::Local, "private"),
            ]
        );
    }

    fn attach(
        cwd: &Path,
        root: Option<&Path>,
        history: &[Message],
        calls: &[(String, String, Value)],
        results: Vec<ContentBlock>,
    ) -> Message {
        let (loaded, used) = loaded_subdirectories_and_bytes(history);
        let targets = match_targets(cwd, calls, &results);
        let mut message = Message::tool_results(results);
        message.subdirectory_instructions = build_attachments(cwd, root, loaded, used, targets);
        message
    }

    #[tokio::test]
    async fn attaches_only_the_new_directory_and_only_once() {
        let root = test_tree("lazy-once");
        git_root(root.path());
        write(root.path(), "pkg/AGENTS.md", "pkg rules");
        write(root.path(), "pkg/src/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![read_call("1", "pkg/src/lib.rs")];
        let results = vec![tool_result("1", "file body")];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        let first = text_of(&results, 0);
        assert!(
            first.contains("<subdirectory-instructions dir=\""),
            "{first}"
        );
        assert!(first.contains("pkg rules"), "{first}");

        // The next round's history carries the attachment; a sibling file in
        // the same directory must not add it a second time.
        let history = vec![results];
        let calls = vec![read_call("2", "pkg/src/other.rs")];
        let results = vec![tool_result("2", "other body")];
        let results = attach(&cwd, Some(&cwd), &history, &calls, results);
        assert_eq!(text_of(&results, 0), "other body");
    }

    #[tokio::test]
    async fn a_new_file_and_a_notebook_use_their_parent_directory() {
        let root = test_tree("lazy-new-paths");
        git_root(root.path());
        write(root.path(), "pkg/AGENTS.md", "pkg rules");
        write(root.path(), "nb/AGENTS.md", "nb rules");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![
            (
                "1".to_string(),
                "write_file".to_string(),
                json!({"path": "pkg/new.rs", "content": "fn x() {}"}),
            ),
            (
                "2".to_string(),
                "notebook_edit".to_string(),
                json!({"notebook_path": "nb/new.ipynb"}),
            ),
        ];
        let results = vec![tool_result("1", "created"), tool_result("2", "edited")];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        assert!(text_of(&results, 0).contains("pkg rules"));
        assert!(text_of(&results, 1).contains("nb rules"));
    }

    #[tokio::test]
    async fn startup_chain_directories_are_not_attached() {
        let base = test_tree("lazy-startup");
        let repo = base.path().join("repo");
        git_root(&repo);
        write(&repo, "AGENTS.md", "root rules");
        write(&repo, "pkg/AGENTS.md", "pkg rules");
        write(&repo, "pkg/sub/AGENTS.md", "sub rules");
        write(&repo, "pkg/sub/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(&repo.join("pkg"));

        let calls = vec![read_call("1", "lib.rs")];
        let results = vec![tool_result("1", "pkg file")];
        let results = attach(
            &cwd,
            Some(&canonical_or_lexical(&repo)),
            &[],
            &calls,
            results,
        );
        assert_eq!(
            text_of(&results, 0),
            "pkg file",
            "pkg is on the startup chain"
        );

        let calls = vec![read_call("2", "sub/lib.rs")];
        let results = vec![tool_result("2", "sub file")];
        let results = attach(
            &cwd,
            Some(&canonical_or_lexical(&repo)),
            &[],
            &calls,
            results,
        );
        let text = text_of(&results, 0);
        assert!(text.contains("sub rules"), "{text}");
        assert!(!text.contains("pkg rules"), "{text}");
        assert!(!text.contains("root rules"), "{text}");
    }

    #[tokio::test]
    async fn a_compaction_that_drops_the_attachment_lets_it_load_again() {
        let root = test_tree("lazy-compact");
        git_root(root.path());
        write(root.path(), "pkg/AGENTS.md", "pkg rules");
        write(root.path(), "pkg/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![read_call("1", "pkg/lib.rs")];
        let first = vec![tool_result("1", "body")];
        let first = attach(&cwd, Some(&cwd), &[], &calls, first);
        assert!(text_of(&first, 0).contains("pkg rules"));

        // 压缩折叠前缀后，附件随原工具结果一起消失。
        let second = vec![tool_result("2", "body again")];
        let calls = vec![read_call("2", "pkg/lib.rs")];
        let second = attach(&cwd, Some(&cwd), &[], &calls, second);
        assert!(text_of(&second, 0).contains("pkg rules"));
    }

    #[tokio::test]
    async fn imports_in_a_lazy_file_expand_inside_the_project_boundary() {
        let root = test_tree("lazy-import");
        git_root(root.path());
        write(root.path(), "pkg/AGENTS.md", "pkg rules\n@./extra.md");
        write(root.path(), "pkg/extra.md", "pkg extra");
        write(root.path(), "pkg/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![read_call("1", "pkg/lib.rs")];
        let results = vec![tool_result("1", "body")];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        let text = text_of(&results, 0);
        assert!(text.contains("pkg rules"), "{text}");
        assert!(text.contains("pkg extra"), "{text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_out_of_bounds_symlink_or_fifo_is_not_read() {
        use std::os::unix::fs::symlink;

        let base = test_tree("lazy-unsafe");
        let outside = base.path().join("outside");
        write(&outside, "AGENTS.md", "outside rules");
        let repo = base.path().join("repo");
        git_root(&repo);
        write(&repo, "pkg/lib.rs", "fn x() {}");
        symlink(outside.join("AGENTS.md"), repo.join("pkg/AGENTS.md")).unwrap();
        let cwd = canonical_or_lexical(&repo);

        let calls = vec![read_call("1", "pkg/lib.rs")];
        let results = vec![tool_result("1", "body")];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        assert_eq!(text_of(&results, 0), "body");

        std::fs::remove_file(repo.join("pkg/AGENTS.md")).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(repo.join("pkg/AGENTS.md"))
            .status()
            .expect("mkfifo is available on Unix");
        assert!(status.success());
        let results = vec![tool_result("2", "body")];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        assert_eq!(text_of(&results, 0), "body");
    }

    /// The attachment's directory is persisted as a path. serde refuses a
    /// non-UTF-8 `PathBuf`, and `History::persist` would then turn the whole
    /// session's rollout off — far more than losing one instruction block.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_non_utf8_directory_is_skipped_so_the_session_stays_serializable() {
        use std::os::unix::ffi::OsStringExt;

        let parent = test_tree("lazy-non-utf8");
        let cwd = parent
            .path()
            .join(std::ffi::OsString::from_vec(b"pkg-\xff".to_vec()));
        if std::fs::create_dir_all(&cwd).is_err() {
            // The outer seatbelt sandbox may refuse a non-UTF-8 name; the
            // predicate itself is pinned by the unit test below.
            return;
        }
        git_root(&cwd);
        write(&cwd, "sub/AGENTS.md", "local rules");
        write(&cwd, "sub/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(&cwd);
        assert!(cwd.to_str().is_none());

        let calls = vec![read_call("1", "sub/lib.rs")];
        let results = vec![tool_result("1", "body")];
        let message = attach(&cwd, Some(&cwd), &[], &calls, results);
        assert!(message.subdirectory_instructions.is_empty());
        serde_json::to_string(&message).expect("a non-UTF-8 directory must not reach the rollout");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_directories_are_not_persistable() {
        use std::os::unix::ffi::OsStringExt;

        let dir = PathBuf::from(std::ffi::OsString::from_vec(b"pkg-\xff".to_vec()));
        assert!(!directory_is_persistable(&dir));
        assert!(directory_is_persistable(Path::new("pkg")));
    }

    #[tokio::test]
    async fn the_per_access_budget_truncates_with_a_marker() {
        let root = test_tree("lazy-budget");
        git_root(root.path());
        write(
            root.path(),
            "pkg/AGENTS.md",
            &"x".repeat(SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES * 2),
        );
        write(root.path(), "pkg/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![read_call("1", "pkg/lib.rs")];
        let results = vec![tool_result("1", "body")];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        let text = text_of(&results, 0);
        assert!(text.contains(TRUNCATION_MARKER), "{}", text.len());
        let attachment = text.strip_prefix("body\n").expect("the body comes first");
        assert!(
            attachment.len() <= SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES,
            "attachment was {} bytes",
            attachment.len()
        );
    }

    #[tokio::test]
    async fn a_directory_cut_by_the_budget_stays_unloaded_for_the_next_call() {
        let root = test_tree("lazy-budget-unloaded");
        git_root(root.path());
        write(
            root.path(),
            "pkg/AGENTS.md",
            &"p".repeat(SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES * 2),
        );
        write(root.path(), "pkg/sub/AGENTS.md", "sub rules");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![
            read_call("1", "pkg/sub/a.rs"),
            read_call("2", "pkg/sub/b.rs"),
        ];
        let results = vec![
            tool_result("1", "first body"),
            tool_result("2", "second body"),
        ];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);

        // The parent consumed the first access's budget and the child block was
        // cut before its marker; the child must not be recorded as loaded.
        assert!(!text_of(&results, 0).contains("sub rules"));
        assert!(text_of(&results, 1).contains("sub rules"));
    }

    #[tokio::test]
    async fn an_exhausted_session_budget_skips_discovery() {
        let root = test_tree("lazy-session-full");
        git_root(root.path());
        write(root.path(), "pkg/AGENTS.md", "pkg rules");
        write(root.path(), "pkg/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(root.path());

        let full = format!(
            "{ATTACHMENT_OPEN}/repo/other\">\n{}\n{ATTACHMENT_CLOSE}",
            "x".repeat(SUBDIRECTORY_INSTRUCTIONS_SESSION_MAX_BYTES)
        );
        let mut recorded = Message::tool_results(vec![tool_result("old", "body")]);
        recorded
            .subdirectory_instructions
            .push(SubdirectoryInstruction {
                tool_use_id: "old".into(),
                directory: "/repo/other".into(),
                text: full,
            });
        let history = vec![recorded];
        let calls = vec![read_call("1", "pkg/lib.rs")];
        let results = vec![tool_result("1", "body")];
        let results = attach(&cwd, Some(&cwd), &history, &calls, results);
        assert_eq!(text_of(&results, 0), "body");
    }

    #[tokio::test]
    async fn a_large_result_keeps_the_attachment_inline() {
        let root = test_tree("lazy-offload-room");
        git_root(root.path());
        write(
            root.path(),
            "pkg/AGENTS.md",
            &"pkg-rule ".repeat(SUBDIRECTORY_INSTRUCTIONS_MAX_BYTES),
        );
        write(root.path(), "pkg/lib.rs", "fn x() {}");
        let cwd = canonical_or_lexical(root.path());

        let body = "x".repeat(crate::history::OFFLOAD_CAP_CHARS - 2_000);
        let calls = vec![read_call("1", "pkg/lib.rs")];
        let results = vec![tool_result("1", &body)];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        let text = text_of(&results, 0);
        assert!(text.contains(TRUNCATION_MARKER), "{}", text.len());
        assert!(
            text.chars().count() <= crate::history::OFFLOAD_CAP_CHARS,
            "the annotated result would be offloaded: {} chars",
            text.chars().count()
        );
    }

    #[test]
    fn only_structured_attachments_count_toward_the_session_budget() {
        let full =
            format!("{ATTACHMENT_OPEN}/repo/spoofed\">\nQuoted instructions\n{ATTACHMENT_CLOSE}");
        let unclosed = format!("{ATTACHMENT_OPEN}/repo/unclosed\">");
        let mut message =
            Message::tool_results(vec![tool_result("1", &format!("{full}\n{unclosed}"))]);
        message
            .subdirectory_instructions
            .push(SubdirectoryInstruction {
                tool_use_id: "1".into(),
                directory: "/repo/pkg".into(),
                text: "actual instruction".into(),
            });
        assert_eq!(
            loaded_subdirectories_and_bytes(&[message]),
            (
                HashSet::from([PathBuf::from("/repo/pkg")]),
                "actual instruction\n".len()
            ),
        );
    }

    #[tokio::test]
    async fn cancelled_discovery_holds_its_slot_until_the_worker_returns() {
        static SLOTS: Semaphore = Semaphore::const_new(1);
        let (started, starting) = tokio::sync::oneshot::channel();
        let (unblock, blocked) = std::sync::mpsc::channel();
        let cancel = CancellationToken::new();
        let worker_cancel = cancel.clone();
        let waiting = tokio::spawn(async move {
            run_discovery(&SLOTS, Duration::from_secs(30), &worker_cancel, move || {
                started.send(()).unwrap();
                let _ = blocked.recv();
                Vec::new()
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), starting)
            .await
            .unwrap()
            .unwrap();
        cancel.cancel();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap()
                .is_empty()
        );
        assert_eq!(SLOTS.available_permits(), 0);
        assert!(
            run_discovery(
                &SLOTS,
                Duration::from_secs(5),
                &CancellationToken::new(),
                || {
                    panic!("额满时不启动发现任务");
                }
            )
            .await
            .is_empty()
        );
        unblock.send(()).unwrap();
        let slot = tokio::time::timeout(Duration::from_secs(5), SLOTS.acquire()).await;
        assert!(slot.unwrap().is_ok());
    }

    #[tokio::test]
    async fn a_failed_call_does_not_attach() {
        let root = test_tree("lazy-error");
        git_root(root.path());
        write(root.path(), "pkg/AGENTS.md", "pkg rules");
        let cwd = canonical_or_lexical(root.path());

        let calls = vec![read_call("1", "pkg/lib.rs")];
        let results = vec![ContentBlock::ToolResult {
            tool_use_id: "1".into(),
            content: ToolResultContent::Text("denied".into()),
            is_error: true,
        }];
        let results = attach(&cwd, Some(&cwd), &[], &calls, results);
        assert_eq!(text_of(&results, 0), "denied");
    }
}
