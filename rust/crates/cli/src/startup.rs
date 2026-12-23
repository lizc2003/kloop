//! Startup wiring: parse the process-global user config and KLOOP_* env once,
//! then combine that immutable policy with each session's cwd-bound project
//! context, sandbox workspace root, skills, and commands.

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use serde_json::json;

use kloop_core::Config;
use kloop_core::agent_type::AgentType;
use kloop_core::hooks::HookDef;
use kloop_core::hooks::HookEvent;
use kloop_core::hooks::Hooks;
use kloop_core::interaction::Questioner;
use kloop_core::permissions::Approver;
use kloop_core::permissions::GlobalPermissionPolicy;
use kloop_core::permissions::PermissionRules;
use kloop_core::permissions::PermissionSession;
use kloop_core::permissions::Permissions;
use kloop_core::permissions::ProjectPermissionPolicy;
use kloop_core::permissions::ProjectPolicyRegistry;
use kloop_core::project::WorkspaceIdentity;
use kloop_core::session_store::SessionDirs;
use kloop_core::session_store::SessionStore;
use kloop_core::shell_env::ShellLoginEnv;
use kloop_core::shell_programs::ShellOverrides;
use kloop_core::shell_programs::ShellPrograms;
use kloop_core::skills::Skill;
use kloop_core::skills::SkillContext as CoreSkillContext;
use kloop_core::skills::SkillSource;
use kloop_core::tools::ToolSource;
use kloop_protocol::AssistantBlock;
use kloop_provider::Provider;
use kloop_server::ConfigSnapshot;
use kloop_server::SandboxConfigInfo;
use kloop_server::SkillContext as ServerSkillContext;
use kloop_server::SkillInfo;
use kloop_server::SkillScope;
use kloop_server::SkillsSnapshot;

use crate::args::CliArgs;
use crate::context;
use crate::project_store::ProjectStore;
use crate::provider_config::ResolvedProviderSettings;
use crate::user_config::UserConfig;

/// Process-wide runtime policy parsed from the one global user config. Cwd is
/// deliberately absent: sessions add only their workspace-specific anchors.
pub(crate) struct RuntimeSettings {
    config_path: PathBuf,
    base_system: String,
    global_permissions: Arc<GlobalPermissionPolicy>,
    project_registry: Arc<ProjectPolicyRegistry>,
    project_store: Option<Arc<ProjectStore>>,
    hooks: Arc<Hooks>,
    sandbox: SandboxSettings,
    agent_types: Arc<Vec<AgentType>>,
    program_limits: kloop_core::ProgramLimits,
    request_reduction: bool,
    defer_threshold: usize,
    /// `[tui]` attention and tab-status settings (plan 304).
    tui: kloop_tui::TuiSettings,
    shell_programs: Arc<ShellPrograms>,
    /// The user's login environment captured once, empty when it could not be
    /// (or `[shells].login_env = false`). Shared by every session this process
    /// builds.
    shell_login_env: Arc<ShellLoginEnv>,
    shell_warnings: Vec<String>,
}

impl RuntimeSettings {
    pub(crate) fn load(config: &UserConfig, mock_mode: bool) -> Result<Self> {
        if mock_mode {
            let (shell_programs, shell_warnings) = mock_shell_programs()?;
            return Ok(Self {
                config_path: PathBuf::new(),
                base_system: kloop_core::context::BASE_SYSTEM.to_string(),
                global_permissions: Arc::new(GlobalPermissionPolicy::empty()),
                project_registry: Arc::new(ProjectPolicyRegistry::default()),
                project_store: None,
                hooks: Arc::new(Hooks::none()),
                sandbox: SandboxSettings::default(),
                agent_types: Arc::new(Vec::new()),
                program_limits: kloop_core::ProgramLimits::default(),
                request_reduction: true,
                defer_threshold: kloop_core::tools::TOOL_DEFER_THRESHOLD,
                tui: kloop_tui::TuiSettings::default(),
                shell_programs: Arc::new(shell_programs),
                shell_login_env: Arc::new(ShellLoginEnv::isolated()),
                shell_warnings,
            });
        }
        let table = config.table();
        let config_path = config.path().to_path_buf();
        let base_system = load_system_prompt(table, &config_path)?;
        let (shell_overrides, login_env_enabled) = load_shell_overrides(table)?;
        let (shell_programs, mut shell_warnings) =
            kloop_core::shell_programs::resolve_shell_programs(shell_overrides)?;
        // `[env]` was applied in `main`, before this runtime existed. It is
        // parsed again here for one reason: the pre-runtime read swallows every
        // error so `--list-sessions` survives a broken file, which would
        // otherwise let a malformed [env] be skipped in silence.
        let env_overrides = crate::user_config::load_env_overrides(table)?;
        let shell_login_env = Arc::new(capture_login_env(
            &shell_programs,
            &env_overrides,
            login_env_enabled,
            &mut shell_warnings,
        ));
        let permission_rules = parse_permission_rules(table)?;
        let global_permissions = Arc::new(GlobalPermissionPolicy::new(
            &permission_rules.deny,
            &permission_rules.ask,
        )?);
        let project_store = Arc::new(ProjectStore::new(crate::project_store::project_store_root(
            &config_path,
        )?));
        Ok(Self {
            config_path,
            base_system,
            global_permissions,
            project_registry: Arc::new(ProjectPolicyRegistry::default()),
            project_store: Some(project_store),
            hooks: Arc::new(Hooks {
                defs: load_hooks(table)?,
            }),
            sandbox: load_sandbox_settings(table)?,
            agent_types: Arc::new(load_agent_types(table)?),
            program_limits: load_program_limits(table)?,
            request_reduction: load_request_reduction(table)?,
            defer_threshold: crate::mcp::load_defer_threshold(table)?,
            tui: load_tui_settings(table)?,
            shell_programs: Arc::new(shell_programs),
            shell_login_env,
            shell_warnings,
        })
    }

    /// The durable project store, absent under `--mock` (hermetic: nothing
    /// on the user's disk is read or written).
    pub(crate) fn project_store(&self) -> Option<&Arc<ProjectStore>> {
        self.project_store.as_ref()
    }

    pub(crate) fn base_system(&self) -> &str {
        &self.base_system
    }

    pub(crate) fn defer_threshold(&self) -> usize {
        self.defer_threshold
    }

    pub(crate) fn tui_settings(&self) -> kloop_tui::TuiSettings {
        self.tui
    }

    pub(crate) fn shell_programs(&self) -> &Arc<ShellPrograms> {
        &self.shell_programs
    }

    pub(crate) fn shell_warnings(&self) -> &[String] {
        &self.shell_warnings
    }
}

/// `[tui]` settings (plan 304). Both keys are optional; an unknown notification
/// method is a configuration error rather than a silent fallback, because the
/// user asked for a specific terminal behavior and should not wonder why it
/// did not happen.
fn load_tui_settings(root: &toml::Table) -> Result<kloop_tui::TuiSettings> {
    let mut settings = kloop_tui::TuiSettings::default();
    let Some(value) = root.get("tui") else {
        return Ok(settings);
    };
    let table = value
        .as_table()
        .context("tui must be a table such as [tui]")?;
    if let Some(value) = table.get("notification") {
        let name = value
            .as_str()
            .context("tui.notification must be one of auto, bell, osc9, osc99, osc777, off")?;
        settings.notification = kloop_tui::NotificationMethod::parse(name).with_context(|| {
            format!(
                "tui.notification = {name:?} is not one of auto, bell, osc9, osc99, osc777, off"
            )
        })?;
    }
    if let Some(value) = table.get("tab_status") {
        settings.tab_status = value
            .as_bool()
            .context("tui.tab_status must be a boolean")?;
    }
    Ok(settings)
}

fn load_system_prompt(root: &toml::Table, config_path: &Path) -> Result<String> {
    use std::io::Read as _;

    let Some(value) = root.get("system_prompt_file") else {
        return Ok(kloop_core::context::BASE_SYSTEM.to_string());
    };
    let path = value
        .as_str()
        .filter(|path| !path.trim().is_empty())
        .context("system_prompt_file must be a non-blank path string")?;
    let path = config_path
        .parent()
        .context("config path has no parent for system_prompt_file")?
        .join(path);
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // 先以非阻塞方式打开再检查同一描述符，避免 FIFO 在类型检查之前挂住启动。
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options
        .open(&path)
        .with_context(|| format!("cannot open system_prompt_file: {}", path.display()))?;
    if !file
        .metadata()
        .with_context(|| format!("cannot inspect system_prompt_file: {}", path.display()))?
        .is_file()
    {
        bail!(
            "system_prompt_file must be a regular file: {}",
            path.display()
        );
    }
    let mut prompt = String::new();
    file.read_to_string(&mut prompt).with_context(|| {
        format!(
            "cannot read system_prompt_file as UTF-8 text: {}",
            path.display()
        )
    })?;
    if prompt.trim().is_empty() {
        bail!(
            "system_prompt_file must contain non-blank text: {}",
            path.display()
        );
    }
    Ok(prompt)
}

/// Skills and user commands are discovered from project and home directories
/// that may hold anything, and `--headless` / `--serve` read them before any
/// interactive trust question. A few hundred KiB is far more than a prompt-pack
/// needs; the cap keeps a link to `/dev/zero` or a runaway file from consuming
/// memory at startup.
const MAX_DISCOVERY_FILE_BYTES: usize = 256 * 1024;

#[derive(Debug)]
enum DiscoveryReadError {
    Missing,
    NotRegular,
    TooLarge { bytes: u64 },
    Read(std::io::Error),
    NotUtf8,
}

impl std::fmt::Display for DiscoveryReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(formatter, "file is missing"),
            Self::NotRegular => write!(formatter, "not a regular file"),
            Self::TooLarge { bytes } => write!(
                formatter,
                "{bytes} bytes, over the {MAX_DISCOVERY_FILE_BYTES} byte limit"
            ),
            Self::Read(error) => write!(formatter, "cannot read: {error}"),
            Self::NotUtf8 => write!(formatter, "not UTF-8 text"),
        }
    }
}

/// A discovered file must be a regular file within the cap. Checked from
/// metadata before opening, and again on the opened descriptor. The two path
/// resolutions are not atomic: a target swapped in between can still be opened,
/// but the post-open check keeps it from being read.
fn check_discovery_file(metadata: &std::fs::Metadata) -> Result<(), DiscoveryReadError> {
    if !metadata.is_file() {
        return Err(DiscoveryReadError::NotRegular);
    }
    if metadata.len() > MAX_DISCOVERY_FILE_BYTES as u64 {
        return Err(DiscoveryReadError::TooLarge {
            bytes: metadata.len(),
        });
    }
    Ok(())
}

/// Open a discovered file without trusting it. The metadata check normally
/// rejects a device or FIFO before any open. A target swapped in between the
/// two path resolutions can still be opened, so Unix adds `O_NONBLOCK` (a FIFO
/// must not park startup) and `O_NOCTTY` (a device must not take the session's
/// controlling terminal), then `fstat`s the same descriptor before reading. The
/// bounded read also stops a file that grows past the cap after the metadata
/// check.
fn read_discovery_file(path: &Path) -> Result<String, DiscoveryReadError> {
    use std::io::Read as _;

    let before = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DiscoveryReadError::Missing);
        }
        Err(error) => return Err(DiscoveryReadError::Read(error)),
    };
    check_discovery_file(&before)?;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DiscoveryReadError::Missing);
        }
        Err(error) => return Err(DiscoveryReadError::Read(error)),
    };
    let metadata = file.metadata().map_err(DiscoveryReadError::Read)?;
    check_discovery_file(&metadata)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
    file.take(MAX_DISCOVERY_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(DiscoveryReadError::Read)?;
    if bytes.len() > MAX_DISCOVERY_FILE_BYTES {
        return Err(DiscoveryReadError::TooLarge {
            bytes: bytes.len() as u64,
        });
    }
    String::from_utf8(bytes).map_err(|_| DiscoveryReadError::NotUtf8)
}

fn load_shell_overrides(root: &toml::Table) -> Result<(ShellOverrides, bool)> {
    let Some(section) = root.get("shells") else {
        return Ok((ShellOverrides::default(), true));
    };
    let section = section.as_table().context("[shells] must be a table")?;
    for key in section.keys() {
        if !matches!(key.as_str(), "bash" | "powershell" | "login_env") {
            bail!("[shells] has unknown key '{key}' (bash | powershell | login_env)");
        }
    }
    let path = |key: &str| -> Result<Option<PathBuf>> {
        section
            .get(key)
            .map(|value| {
                value
                    .as_str()
                    .map(PathBuf::from)
                    .with_context(|| format!("shells.{key} must be an absolute path string"))
            })
            .transpose()
    };
    let login_env = section
        .get("login_env")
        .map(|value| {
            value
                .as_bool()
                .context("shells.login_env must be a boolean")
        })
        .transpose()?
        .unwrap_or(true);
    Ok((
        ShellOverrides {
            bash: path("bash")?,
            powershell: path("powershell")?,
        },
        login_env,
    ))
}

/// Capture the user's login environment once, so tool shells do not re-run a
/// login profile (and its `path_helper` `PATH` reshuffle) on every command.
///
/// Any failure is a warning, never fatal: without a capture the shell tools
/// keep the login `-lc` form, which is what kloop did before.
#[cfg(unix)]
fn capture_login_env(
    shell_programs: &ShellPrograms,
    env_overrides: &[(String, String)],
    enabled: bool,
    warnings: &mut Vec<String>,
) -> ShellLoginEnv {
    if !enabled {
        return ShellLoginEnv::none();
    }
    let Some(shell) = shell_programs.bash.as_ref() else {
        return ShellLoginEnv::none();
    };
    let (env, warning) = ShellLoginEnv::capture(&shell.executable, env_overrides);
    warnings.extend(warning);
    env
}

/// No `$SHELL` to capture off Unix, and the login `-lc` shape there is the Git
/// Bash kloop already validated.
#[cfg(not(unix))]
fn capture_login_env(
    _shell_programs: &ShellPrograms,
    _env_overrides: &[(String, String)],
    _enabled: bool,
    _warnings: &mut Vec<String>,
) -> ShellLoginEnv {
    ShellLoginEnv::none()
}

fn mock_shell_programs() -> Result<(ShellPrograms, Vec<String>)> {
    Ok((ShellPrograms::test_fixture(), Vec::new()))
}

/// Parse `[[hooks]]` tables from the global user config. A missing section is
/// an empty list; malformed entries are errors.
fn load_hooks(root: &toml::Table) -> Result<Vec<HookDef>> {
    let Some(entries) = root.get("hooks") else {
        return Ok(Vec::new());
    };
    let entries = entries
        .as_array()
        .context("[[hooks]] must be an array of tables")?;
    let mut defs = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let spec = entry
            .as_table()
            .with_context(|| format!("hooks[{i}] must be a table"))?;
        for key in spec.keys() {
            if !matches!(key.as_str(), "event" | "command" | "matcher" | "timeout_ms") {
                bail!(
                    "hooks[{i}] has unknown key '{key}' (event | command | matcher | timeout_ms)"
                );
            }
        }
        let event = spec
            .get("event")
            .and_then(|v| v.as_str())
            .with_context(|| format!("hooks[{i}] needs an 'event' string"))?;
        let event = HookEvent::parse(event).with_context(|| {
            format!("hooks[{i}] has unknown event '{event}' (pre_turn | post_turn | pre_tool | post_tool | subagent_start | subagent_stop)")
        })?;
        let command: Vec<String> = spec
            .get("command")
            .and_then(|v| v.as_array())
            .and_then(|list| {
                list.iter()
                    .map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .with_context(|| format!("hooks[{i}] needs a 'command' string array"))?;
        if command.is_empty() {
            bail!("hooks[{i}].command must not be empty");
        }
        let matcher = match spec.get("matcher") {
            None => None,
            Some(v) => {
                let m = v
                    .as_str()
                    .with_context(|| format!("hooks[{i}].matcher must be a string"))?;
                if event.matcher_subject().is_none() {
                    bail!(
                        "hooks[{i}]: matcher is only valid for pre_tool/post_tool (tool name) and subagent_start/subagent_stop (agent type), not {}",
                        event.name()
                    );
                }
                Some(m.to_string())
            }
        };
        let timeout_ms = match spec.get("timeout_ms") {
            None => kloop_core::hooks::DEFAULT_TIMEOUT_MS,
            Some(v) => v
                .as_integer()
                .filter(|&t| t > 0)
                .with_context(|| format!("hooks[{i}].timeout_ms must be a positive integer"))?
                as u64,
        };
        defs.push(HookDef {
            event,
            command,
            matcher,
            timeout_ms,
        });
    }
    Ok(defs)
}

/// Global deny/ask rules from `[permissions]`, with KLOOP_DENY / KLOOP_ASK
/// (comma-separated) appended once at process startup. Legacy allow input is rejected.
fn parse_permission_rules(root: &toml::Table) -> Result<PermissionRules> {
    let mut rules = PermissionRules::default();
    if let Some(section) = root.get("permissions") {
        let section = section
            .as_table()
            .context("[permissions] must be a table")?;
        for key in section.keys() {
            if key == "allow" {
                bail!(
                    "permissions.allow is no longer supported; remove it from ~/.kloop/config.toml and approve rules separately in each project"
                );
            }
            if !matches!(key.as_str(), "deny" | "ask") {
                bail!("[permissions] has unknown key '{key}' (deny | ask)");
            }
        }
        let read = |key: &str, out: &mut Vec<String>| -> Result<()> {
            let Some(entries) = section.get(key) else {
                return Ok(());
            };
            let list = entries
                .as_array()
                .with_context(|| format!("permissions.{key} must be an array of strings"))?;
            for entry in list {
                out.push(
                    entry
                        .as_str()
                        .with_context(|| format!("permissions.{key} must be an array of strings"))?
                        .to_string(),
                );
            }
            Ok(())
        };
        read("deny", &mut rules.deny)?;
        read("ask", &mut rules.ask)?;
    }
    Ok(rules)
}

fn load_project_permission_policy(
    store: &Arc<ProjectStore>,
    registry: &Arc<ProjectPolicyRegistry>,
    project_id: kloop_core::project::ProjectId,
    notify: &kloop_tui::NoteFn,
) -> Arc<ProjectPermissionPolicy> {
    let register = |snapshot| {
        let writer: Arc<dyn kloop_core::permissions::ProjectPermissionWriter> = store.clone();
        registry.get_or_insert(project_id.clone(), snapshot, writer)
    };
    let unavailable = |err: anyhow::Error| {
        registry.invalidate(&project_id);
        // 看了就知道怎么改：原因、文件位置、每条能照做的修法；用警告记号让前端醒目显示。
        let text = format!(
            "durable project approvals are off for this session\n  full report: kloop --check-permissions {project_id}\n{}",
            store.load_failure_report(&project_id, &err)
        );
        notify(&kloop_core::event::warning_note(&text));
        Arc::new(ProjectPermissionPolicy::unavailable())
    };
    match store.load_blocking(&project_id) {
        Ok(snapshot) if snapshot.revision == 0 => {
            // Missing policy state is an authoritative revocation, but a load
            // may have raced a same-process durable write. Clear the live view,
            // then re-read before publishing the empty policy.
            registry.invalidate(&project_id);
            match store.load_blocking(&project_id) {
                Ok(snapshot) => register(snapshot),
                Err(err) => unavailable(err),
            }
        }
        Ok(snapshot) => register(snapshot),
        Err(err) => unavailable(err),
    }
}

/// Build one workspace permission view from process-global constraints, the
/// project registry, and a fresh session scope.
fn build_permissions(
    args: &CliArgs,
    identity: &WorkspaceIdentity,
    settings: &RuntimeSettings,
    approver: Arc<dyn Approver>,
    notify: kloop_tui::NoteFn,
) -> Result<Permissions> {
    if args.mock {
        return Ok(Permissions::allow_all());
    }

    let project = match (
        identity.project_id().cloned(),
        settings.project_store.as_ref(),
    ) {
        (Some(project_id), Some(store)) => {
            load_project_permission_policy(store, &settings.project_registry, project_id, &notify)
        }
        _ => {
            if let kloop_core::project::ProjectIdentityStatus::Unavailable(reason) =
                identity.status()
            {
                notify(&kloop_core::event::warning_note(&format!(
                    "project identity unavailable ({reason}); durable project approvals are disabled for this session"
                )));
            }
            Arc::new(ProjectPermissionPolicy::unavailable())
        }
    };
    Ok(Permissions::from_layers(
        Arc::clone(&settings.global_permissions),
        project,
        Arc::new(PermissionSession::new(args.permission_mode, Some(approver))),
        identity.clone(),
    ))
}

/// `[sandbox]` in the global user config: `enabled` (default true),
/// `allow_network` (default false), `writable_roots` (extra writable
/// directories, default none), `trust_sandboxed` (default true: sandboxed bash
/// skips the asking layers of the permission gate), `writable_cache` (default
/// true: the platform user cache directory stays writable, plan 326). A
/// sandbox-denied command is always offered for an unsandboxed re-run; there is
/// no switch for it (plan 283 removed `escalate`).
struct SandboxSettings {
    enabled: bool,
    allow_network: bool,
    writable_roots: Vec<PathBuf>,
    /// The config spelling of core's `SandboxPolicy::auto_allow`. The engine
    /// keeps its own word for the mechanism; what the user writes says what it
    /// means — a command that already ran inside the sandbox is trusted.
    trust_sandboxed: bool,
    writable_cache: bool,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_network: false,
            writable_roots: Vec::new(),
            trust_sandboxed: true,
            writable_cache: true,
        }
    }
}

/// Custom agent types from global `[agents.<name>]`: each is a table with a
/// required `description` and optional `system` / `model` / `tools` (string
/// array). Order follows the file so the task description lists them stably.
pub(crate) fn load_agent_types(root: &toml::Table) -> Result<Vec<AgentType>> {
    let Some(agents) = root.get("agents") else {
        return Ok(Vec::new());
    };
    let agents = agents
        .as_table()
        .context("[agents] must be a table of named agent definitions")?;
    let mut types = Vec::new();
    for (name, def) in agents {
        let def = def
            .as_table()
            .with_context(|| format!("[agents.{name}] must be a table"))?;
        for key in def.keys() {
            if !matches!(key.as_str(), "description" | "system" | "model" | "tools") {
                bail!(
                    "[agents.{name}] has unknown key '{key}' (description | system | model | tools)"
                );
            }
        }
        let description = def
            .get("description")
            .and_then(|v| v.as_str())
            .with_context(|| format!("[agents.{name}] needs a 'description' string"))?
            .to_string();
        let str_field = |key: &str| -> Result<Option<String>> {
            match def.get(key) {
                None => Ok(None),
                Some(v) => {
                    let value = v
                        .as_str()
                        .with_context(|| format!("[agents.{name}].{key} must be a string"))?;
                    if key == "model" && value.trim().is_empty() {
                        bail!("[agents.{name}].model must be a non-blank string");
                    }
                    Ok(Some(value.to_string()))
                }
            }
        };
        let tools = match def.get("tools") {
            None => None,
            Some(v) => {
                let list = v.as_array().with_context(|| {
                    format!("[agents.{name}].tools must be an array of strings")
                })?;
                let mut names = Vec::new();
                for entry in list {
                    names.push(
                        entry
                            .as_str()
                            .with_context(|| {
                                format!("[agents.{name}].tools must be an array of strings")
                            })?
                            .to_string(),
                    );
                }
                Some(names)
            }
        };
        types.push(AgentType {
            name: name.clone(),
            description,
            system: str_field("system")?,
            model: str_field("model")?,
            tools,
        });
    }
    Ok(types)
}

/// Skills discovered from `.kloop/skills/<name>/SKILL.md` (plan 28): the
/// project's dir (cwd-relative), then the global `~/.kloop/skills/`. A skill
/// downloaded for the Agent Skills ecosystem works as-is once its directory is
/// dropped in — the SKILL.md format is what matters, so we scan only kloop's
/// own dir, not cc's `.claude/`. The project layer wins on a name collision,
/// letting it override a global skill. A malformed skill is skipped with a
/// warning, never an error; `--mock` skips discovery entirely (hermetic) but
/// still gets the builtins, which touch no filesystem.
pub(crate) fn load_skills(cwd: &Path) -> (Vec<Skill>, Vec<String>) {
    let home = std::env::home_dir();
    let mut skill_roots = vec![cwd.join(".kloop").join("skills")];
    let mut command_roots = vec![cwd.join(".kloop").join("commands")];
    if let Some(home) = &home {
        skill_roots.push(home.join(".kloop").join("skills"));
        command_roots.push(home.join(".kloop").join("commands"));
    }
    let (skills, mut warnings) = skills_from_roots(&skill_roots);
    let skills = merge_first_wins(skills, kloop_core::skills::builtin());
    // User commands (plan 36) join the same registry as `SkillSource::Command`
    // entries, so the rest of the wiring is unchanged.
    let (commands, command_warnings) = commands_from_roots(&command_roots);
    warnings.extend(command_warnings);
    (merge_first_wins(skills, commands), warnings)
}

/// Fold `extra` behind `primary`, with `primary` keeping a name collision — the
/// same first-name-wins rule the discovery roots already follow between
/// themselves. It is extended one layer down in two places, so a project can
/// replace a shipped skill, and a skill wins over a command of the same name.
/// Split out so both precedences are testable without touching the filesystem.
fn merge_first_wins(mut primary: Vec<Skill>, extra: Vec<Skill>) -> Vec<Skill> {
    let taken: std::collections::HashSet<&str> = primary.iter().map(|s| s.name.as_str()).collect();
    let fresh: Vec<Skill> = extra
        .into_iter()
        .filter(|s| !taken.contains(s.name.as_str()))
        .collect();
    primary.extend(fresh);
    primary
}

/// Cwd-scoped metadata for the native `skills/list` read surface. User commands
/// share the runtime registry but are intentionally omitted here: they are
/// slash shortcuts, not model-invocable skills. Bodies/allowed-tools are also
/// omitted so listing cannot disclose prompt contents.
pub(crate) fn server_skills_snapshot(cwd: &Path) -> SkillsSnapshot {
    let (skills, warnings) = load_skills(cwd);
    let project_root = cwd.join(".kloop").join("skills");
    let skills = skills
        .into_iter()
        .filter(|skill| skill.source.model_invocable())
        .map(|skill| {
            let scope = match skill.source {
                // A builtin has no directory, so the path-prefix test below would
                // mislabel it as a user skill.
                SkillSource::Builtin => SkillScope::Builtin,
                _ if Path::new(&skill.dir).starts_with(&project_root) => SkillScope::Project,
                _ => SkillScope::User,
            };
            let context = match skill.context {
                CoreSkillContext::Inline => ServerSkillContext::Inline,
                CoreSkillContext::Fork => ServerSkillContext::Fork,
            };
            SkillInfo {
                name: skill.name,
                description: skill.description,
                // Empty for a builtin: there is no file to open.
                path: match skill.source {
                    SkillSource::Builtin => String::new(),
                    _ => Path::new(&skill.dir)
                        .join("SKILL.md")
                        .to_string_lossy()
                        .to_string(),
                },
                scope,
                context,
                model: skill.model,
            }
        })
        .collect();
    SkillsSnapshot {
        cwd: cwd.to_string_lossy().to_string(),
        skills,
        warnings,
    }
}

/// Sorted top-level candidates under `roots`, in root order. `wanted` maps one
/// directory entry to the file to read, or `None` when it is not a candidate.
/// Sorting keeps the catalog (and the prompt-cache prefix it rides in) stable
/// across runs; a missing root is simply absent.
fn entries_from_roots(
    roots: &[PathBuf],
    wanted: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter_map(|path| wanted(&path))
            .collect();
        found.sort();
        files.extend(found);
    }
    files
}

/// Walk command roots in order (earlier roots win on name collision), reading
/// each top-level `*.md` as a single-file user command (plan 36). Subdirectory
/// namespaces are deferred, so nested files are not walked. Mirrors
/// [`skills_from_roots`]; a malformed command is skipped with a warning.
fn commands_from_roots(roots: &[PathBuf]) -> (Vec<Skill>, Vec<String>) {
    let mut commands = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let files = entries_from_roots(roots, |path| {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            .then(|| path.to_path_buf())
    });
    for file in files {
        let content = match read_discovery_file(&file) {
            Ok(content) => content,
            Err(DiscoveryReadError::Missing) => continue,
            Err(error) => {
                warnings.push(format!("skipped command at {}: {error}", file.display()));
                continue;
            }
        };
        let name = file
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let dir = file
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        match Skill::parse_command(name, &dir, &content) {
            // First name wins: a project command overrides a global one.
            Ok(cmd) if seen.insert(cmd.name.clone()) => commands.push(cmd),
            Ok(_) => {}
            Err(e) => warnings.push(format!("skipped command at {}: {e}", file.display())),
        }
    }
    (commands, warnings)
}

/// Walk skill roots in order (earlier roots win on name collision), reading each
/// `<name>/SKILL.md`. Split from [`load_skills`] so the discovery logic is
/// testable without touching `$HOME`. Missing roots are simply absent.
fn skills_from_roots(roots: &[PathBuf]) -> (Vec<Skill>, Vec<String>) {
    let mut skills = Vec::new();
    let mut warnings = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let files = entries_from_roots(roots, |path| path.is_dir().then(|| path.join("SKILL.md")));
    for skill_md in files {
        let content = match read_discovery_file(&skill_md) {
            Ok(content) => content,
            // A directory without a SKILL.md is not a skill, not a warning.
            Err(DiscoveryReadError::Missing) => continue,
            Err(error) => {
                warnings.push(format!("skipped skill at {}: {error}", skill_md.display()));
                continue;
            }
        };
        let dir = skill_md.parent().unwrap_or(Path::new(""));
        let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        match Skill::parse(dir_name, &dir.display().to_string(), &content) {
            // First name wins: a project skill silently overrides a global
            // one (the ecosystem's expected override), so no shadow warning.
            Ok(skill) if seen.insert(skill.name.clone()) => skills.push(skill),
            Ok(_) => {}
            Err(e) => warnings.push(format!("skipped skill at {}: {e}", skill_md.display())),
        }
    }
    (skills, warnings)
}

fn load_sandbox_settings(root: &toml::Table) -> Result<SandboxSettings> {
    let mut settings = SandboxSettings::default();
    let Some(section) = root.get("sandbox") else {
        return Ok(settings);
    };
    let section = section.as_table().context("[sandbox] must be a table")?;
    for (key, value) in section {
        match key.as_str() {
            "enabled" => {
                settings.enabled = value
                    .as_bool()
                    .context("sandbox.enabled must be a boolean")?;
            }
            "allow_network" => {
                settings.allow_network = value
                    .as_bool()
                    .context("sandbox.allow_network must be a boolean")?;
            }
            "writable_roots" => {
                let list = value
                    .as_array()
                    .context("sandbox.writable_roots must be an array of strings")?;
                for entry in list {
                    settings.writable_roots.push(PathBuf::from(
                        entry
                            .as_str()
                            .context("sandbox.writable_roots must be an array of strings")?,
                    ));
                }
            }
            "trust_sandboxed" => {
                settings.trust_sandboxed = value
                    .as_bool()
                    .context("sandbox.trust_sandboxed must be a boolean")?;
            }
            "writable_cache" => {
                settings.writable_cache = value
                    .as_bool()
                    .context("sandbox.writable_cache must be a boolean")?;
            }
            other => bail!(
                "[sandbox] has unknown key '{other}' (enabled | allow_network | writable_roots | trust_sandboxed | writable_cache)"
            ),
        }
    }
    Ok(settings)
}

/// `[program]` in the global user config (all optional; defaults in
/// `Limits::default`): `memory_mb`, `stack_kb`, `cpu_secs` (engine resource
/// limits) and `max_agents`, `max_concurrency`, `max_items` (orchestration
/// ceilings). Bounds one `run_program` (code-mode) run.
fn load_program_limits(root: &toml::Table) -> Result<kloop_core::ProgramLimits> {
    let mut limits = kloop_core::ProgramLimits::default();
    if let Some(section) = root.get("program") {
        let section = section.as_table().context("[program] must be a table")?;
        for (key, value) in section {
            let need = || {
                value
                    .as_integer()
                    .filter(|&number| number > 0)
                    .with_context(|| format!("program.{key} must be a positive integer"))
            };
            // A config number is unbounded; the multiplication into bytes is
            // not. Saturating silently would make a typo look like a real
            // limit, so reject the pair instead.
            let scaled = |factor: i64| -> Result<usize> {
                need()?
                    .checked_mul(factor)
                    .and_then(|bytes| usize::try_from(bytes).ok())
                    .with_context(|| format!("program.{key} is too large"))
            };
            match key.as_str() {
                "memory_mb" => limits.memory_bytes = scaled(1024 * 1024)?,
                "stack_kb" => limits.max_stack_bytes = scaled(1024)?,
                "cpu_secs" => limits.cpu_burst = Duration::from_secs(need()? as u64),
                "max_agents" => limits.max_agents = need()? as u64,
                "max_concurrency" => limits.max_concurrency = need()? as usize,
                "max_items" => limits.max_items_per_call = need()? as usize,
                other => bail!(
                    "[program] has unknown key '{other}' (memory_mb | stack_kb | cpu_secs | max_agents | max_concurrency | max_items)"
                ),
            }
        }
    }
    Ok(limits)
}

/// `[context] request_reduction` (default true): whether requests carry older
/// tool results as stubs. It never touches the history, so turning it off
/// restores the full requests at once.
fn load_request_reduction(root: &toml::Table) -> Result<bool> {
    let mut enabled = true;
    if let Some(section) = root.get("context") {
        let section = section.as_table().context("[context] must be a table")?;
        for (key, value) in section {
            match key.as_str() {
                "request_reduction" => {
                    enabled = value
                        .as_bool()
                        .context("context.request_reduction must be a boolean")?;
                }
                other => bail!("[context] has unknown key '{other}' (request_reduction)"),
            }
        }
    }
    Ok(enabled)
}

/// The session sandbox policy, or None with a warning when unavailable —
/// fail-open like hooks: the permission gate stays the enforcement layer. The
/// global switches are process-stable; cwd is the per-session writable root.
pub(crate) fn build_sandbox(
    args: &CliArgs,
    cwd: &Path,
    runtime: &RuntimeSettings,
    offload_dir: &Path,
    warn: impl Fn(&str),
) -> Result<Option<Arc<kloop_core::sandbox::SandboxPolicy>>> {
    let home = std::env::home_dir();
    build_sandbox_for_home(args, cwd, runtime, offload_dir, home.as_deref(), warn)
}

fn build_sandbox_for_home(
    args: &CliArgs,
    cwd: &Path,
    runtime: &RuntimeSettings,
    offload_dir: &Path,
    home: Option<&Path>,
    warn: impl Fn(&str),
) -> Result<Option<Arc<kloop_core::sandbox::SandboxPolicy>>> {
    // --mock stays hermetic; the env escape hatch was captured at startup.
    if args.mock {
        return Ok(None);
    }
    let settings = &runtime.sandbox;
    if !settings.enabled {
        return Ok(None);
    }
    match kloop_core::sandbox::availability() {
        Ok(()) => {
            let private_state_root =
                crate::project_store::project_store_root(&runtime.config_path)?;
            let mut policy = kloop_core::sandbox::SandboxPolicy::workspace(
                cwd,
                &settings.writable_roots,
                settings.allow_network,
            )
            .with_denied_read_path(&private_state_root)
            .with_denied_write_path(&private_state_root)
            // The store as a whole stays denied — config.toml holds the provider
            // credential and sessions/ holds every project's transcript. Only the
            // offload directory is read-back: it is the model's own oversized tool
            // output, which it was handed a preview of and a path to. Writes there
            // remain denied.
            .with_allowed_read_path(offload_dir);
            if !settings.writable_cache {
                policy = policy.without_toolchain_cache();
            }
            if let Some(home) = home {
                policy = policy.with_credential_roots(home);
            }
            policy.auto_allow = settings.trust_sandboxed;
            Ok(Some(Arc::new(policy)))
        }
        Err(reason) => {
            warn(&kloop_core::event::warning_note(&format!(
                "sandbox unavailable ({reason}); bash commands run unsandboxed"
            )));
            Ok(None)
        }
    }
}

/// The default when the provider declares no window. Deliberately
/// conservative: it has to be safe for the smallest model anyone routes to,
/// which is why a provider that knows better should say so in
/// `providers.<id>.context_window` or `models."<id>".context_window`.
const DEFAULT_CONTEXT_WINDOW: u64 = 200_000;

/// Safe effective-config allowlist for native `config/read`. The source table
/// may contain secrets, but only these non-sensitive values cross the protocol.
pub(crate) fn server_config_snapshot(
    args: &CliArgs,
    cwd: &Path,
    provider: &ResolvedProviderSettings,
    runtime: &RuntimeSettings,
) -> Result<ConfigSnapshot> {
    let settings = &runtime.sandbox;
    let sandbox_enabled =
        !args.mock && settings.enabled && kloop_core::sandbox::availability().is_ok();
    Ok(ConfigSnapshot {
        cwd: cwd.to_string_lossy().to_string(),
        route: Some(provider.initial_route().public_route()),
        permission_mode: if args.mock {
            "mock".into()
        } else {
            args.permission_mode.label().into()
        },
        context_window: provider
            .initial_context_window()
            .or(Some(DEFAULT_CONTEXT_WINDOW)),
        defer_threshold: runtime.defer_threshold,
        sandbox: SandboxConfigInfo {
            enabled: sandbox_enabled,
            allow_network: !args.mock && settings.allow_network,
            auto_allow: !args.mock && settings.trust_sandboxed,
        },
        worktree_enabled: !args.mock,
    })
}

fn scheduler_for_session(
    args: &CliArgs,
    runtime: &RuntimeSettings,
    identity: &WorkspaceIdentity,
    inbox: Arc<kloop_core::inbox::Inbox>,
) -> Result<Arc<kloop_core::scheduler::Scheduler>> {
    if args.mock {
        return Ok(kloop_core::scheduler::Scheduler::in_memory(inbox));
    }
    let project_key = identity.scheduler_key();
    let global = runtime
        .config_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("global config path has no parent"))?;
    let store = kloop_core::scheduler::DurableStore::new(
        global
            .join("scheduler")
            .join(&project_key)
            .join("scheduled_tasks.json"),
        project_key,
    );
    Ok(kloop_core::scheduler::Scheduler::persistent(
        inbox,
        store,
        kloop_core::scheduler::SchedulerTimeZone::from_environment(),
    ))
}

/// The cwd-bound pieces every session build needs before its `Config` can be
/// assembled. Server mode builds one per thread and single-session front-ends
/// build one at startup; both do the same four steps in the same order, and
/// the order is load-bearing: the session partition is resolved before the
/// sandbox because the policy carves its offload directory back out of the
/// otherwise denied private-state root.
pub(crate) struct WorkspaceSetup {
    pub(crate) project: context::GatheredContext,
    pub(crate) session_dirs: SessionDirs,
    pub(crate) sandbox: Option<Arc<kloop_core::sandbox::SandboxPolicy>>,
    pub(crate) skills: Arc<Vec<Skill>>,
}

pub(crate) fn prepare_workspace(
    args: &CliArgs,
    cwd: &Path,
    runtime: &RuntimeSettings,
    session_store: &SessionStore,
    identity: &WorkspaceIdentity,
    warn: &dyn Fn(&str),
) -> Result<WorkspaceSetup> {
    let mut project = if args.mock {
        context::mock(cwd)
    } else {
        context::gather(cwd, runtime.base_system(), identity)
    };
    for warning in &project.warnings {
        warn(warning);
    }
    let session_dirs = session_store
        .ensure_with(identity)
        .context("cannot create the session directory")?;
    if !args.mock {
        let dir = session_store.memory_dir_with(identity);
        match kloop_core::memory::ProjectMemory::open(dir.clone()) {
            Ok(memory) => project.memory = Some(memory),
            Err(error) => {
                warn(&kloop_core::event::warning_note(&format!(
                    "project memory could not be read ({error:#}); the session starts without an \
                     index, and the memory tool will report the path error until it is fixed"
                )));
                project.memory = Some(kloop_core::memory::ProjectMemory::open_unindexed(dir));
            }
        }
    }
    let sandbox = build_sandbox(args, cwd, runtime, &session_dirs.offload, warn)?;
    let skills = Arc::new(if args.mock {
        kloop_core::skills::builtin()
    } else {
        let (skills, warnings) = load_skills(cwd);
        for warning in &warnings {
            warn(warning);
        }
        skills
    });
    Ok(WorkspaceSetup {
        project,
        session_dirs,
        sandbox,
        skills,
    })
}

/// Put a built `Config` on the route its session was opened on and bind it to
/// the session id. `--mock` has no wall-clock provider to reopen on, so it
/// keeps the configured route and only adopts the session's revision — the
/// same file, reached without a provider call.
pub(crate) fn finalize_session_config(
    args: &CliArgs,
    cfg: &mut Config,
    session_route: &kloop_core::provider_route::FrozenProviderRoute,
    session_id: &str,
) -> Result<()> {
    cfg.provider_route = if args.mock {
        cfg.provider_route
            .at_revision(session_route.revision())
            .map_err(anyhow::Error::new)?
    } else {
        session_route.clone()
    };
    cfg.bind_session(session_id.to_string())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn config_from_settings(
    args: &CliArgs,
    provider: &ResolvedProviderSettings,
    runtime: &RuntimeSettings,
    approver: Arc<dyn Approver>,
    questioner: Option<Arc<dyn Questioner>>,
    notify: kloop_tui::NoteFn,
    tool_sources: &[Arc<dyn ToolSource>],
    project: &context::GatheredContext,
    identity: &WorkspaceIdentity,
    sandbox: Option<Arc<kloop_core::sandbox::SandboxPolicy>>,
    skills: Arc<Vec<Skill>>,
    cwd: &Path,
    session_dirs: &SessionDirs,
) -> Result<Config> {
    let permissions = Arc::new(build_permissions(
        args, identity, runtime, approver, notify,
    )?);
    let inbox: Arc<kloop_core::inbox::Inbox> = Default::default();
    let scheduler = scheduler_for_session(args, runtime, identity, Arc::clone(&inbox))?;
    // The main agent's cwd anchor is the process cwd, carried by the identity;
    // a worktree sub-agent later rewires its own clone off this.
    let cwd = cwd.to_path_buf();
    let questions_enabled = questioner.is_some();
    scheduler.set_missed_confirmation_available(questions_enabled);
    let (provider_catalog, provider_route) = if args.mock {
        kloop_core::provider_route::ProviderCatalog::from_provider(
            "mock",
            Provider::mock(mock_demo_turns()),
            "mock",
            vec!["mock".into()],
        )
        .map_err(anyhow::Error::msg)?
    } else {
        (provider.catalog(), provider.initial_route())
    };
    Ok(Config {
        provider_catalog,
        provider_route,
        system: project.system.clone(),
        project_instructions: project.instructions.clone(),
        project_memory: project.memory.clone(),
        max_rounds: None,
        cwd,
        offload_dir: session_dirs.offload.clone(),
        sessions_dir: session_dirs.sessions.clone(),
        context_window: provider
            .initial_context_window()
            .or(Some(DEFAULT_CONTEXT_WINDOW)),
        // Always derived per (provider, model) and re-derived on every
        // `/provider` switch; only test fixtures pin a fixed window.
        context_budget: kloop_core::config::ContextBudgetSource::Catalog {
            fallback: Some(DEFAULT_CONTEXT_WINDOW),
        },
        permissions,
        questioner,
        file_state: Default::default(),
        tool_sources: tool_sources.to_vec(),
        // The caller stamps the real session id once it knows it (after
        // open_history / per server thread).
        session_id: String::new(),
        local_agent: kloop_core::agent_mailbox::LocalAgentContext::root(Arc::clone(&inbox)),
        hooks: Arc::clone(&runtime.hooks),
        background_shells: kloop_core::tools::BackgroundShells::new(),
        shell_programs: Arc::clone(&runtime.shell_programs),
        shell_login_env: Arc::clone(&runtime.shell_login_env),
        powershell_execution_gate: Default::default(),
        background_executions: kloop_core::tools::BackgroundExecutions::new(),
        cleanup_tasks: Default::default(),
        sandbox,
        agent_types: Arc::clone(&runtime.agent_types),
        tool_allowlist: None,
        defer_threshold: runtime.defer_threshold,
        unlocked_tools: Default::default(),
        todos: Default::default(),
        inbox,
        scheduler,
        program_limits: runtime.program_limits,
        request_reduction: runtime.request_reduction,
        skills,
        active_worktree: Arc::new(kloop_core::worktree::ActiveWorktreeState::default()),
        surface: kloop_core::config::SurfaceCapabilities {
            questions: questions_enabled,
            plan_control: !args.headless,
            // Plan 113: the QuickJS engine keeps one model-facing door and it is
            // `workflow`. Nothing is deleted — flip this to restore run_program.
            program: false,
            workflow: !args.headless,
            worktree: !args.mock,
            scheduler: !args.mock,
        },
    })
}

/// Scripted turns for `--mock`, exercising all five bets plus the root-owned todo
/// list without an API key: round 1 writes the list down, round 2 rewrites the
/// same list with the first row finished,
/// round 3 batches two read-only bash calls concurrently, round 4 runs an unsafe
/// command whose oversized output triggers offloading, round 5 reads it back,
/// round 6 spawns a result-only sub-agent (round 7 is the sub-agent's own reply),
/// and round 8 finishes with plain text.
fn mock_demo_turns() -> Vec<Vec<AssistantBlock>> {
    let tool_use = |id: &str, name: &str, input: serde_json::Value| AssistantBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    };
    let text = |t: &str| AssistantBlock::Text { text: t.into() };
    vec![
        vec![
            text("Writing down the plan…\n"),
            tool_use(
                "t0",
                "todo_write",
                json!({"todos":[
                    {"subject":"Look around","status":"in_progress"},
                    {"subject":"Offload output","status":"pending"},
                ]}),
            ),
        ],
        vec![
            text("Advancing the list…\n"),
            tool_use(
                "t0b",
                "todo_write",
                json!({"todos":[
                    {"subject":"Look around","status":"completed"},
                    {"subject":"Offload output","status":"in_progress"},
                ]}),
            ),
        ],
        vec![
            text("Looking around (these two run as one concurrent batch)…\n"),
            tool_use("t1", "bash", json!({"command": "pwd"})),
            tool_use("t2", "bash", json!({"command": "ls"})),
        ],
        vec![
            text(
                "Now a non-read-only command with huge output (runs sequentially, result gets offloaded)…\n",
            ),
            tool_use(
                "t3",
                "bash",
                json!({"command": "yes offload-me | head -n 3000"}),
            ),
        ],
        vec![
            text("Querying the saved output in place…\n"),
            tool_use("t4", "bash", json!({"command": "wc -l"})),
        ],
        vec![
            text("Delegating to a sub-agent…\n"),
            tool_use("t5", "run_agent", json!({"prompt": "say hi"})),
        ],
        // consumed by the sub-agent's own run_turn
        vec![text("hi from the sub-agent")],
        vec![text(
            "Demo complete: root-owned todos, parallel batch, offload + query-in-place, and a result-only sub-agent all worked.",
        )],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(raw: &str) -> toml::Table {
        raw.parse().unwrap()
    }

    #[test]
    fn shells_section_parses_only_path_overrides() {
        let root = config(
            r#"
[shells]
bash = 'C:\Program Files\Git\bin\bash.exe'
powershell = 'C:\Program Files\PowerShell\7\pwsh.exe'
"#,
        );
        let (overrides, login_env) = load_shell_overrides(&root).unwrap();
        assert_eq!(
            overrides.bash,
            Some(PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"))
        );
        assert_eq!(
            overrides.powershell,
            Some(PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"))
        );
        assert!(login_env, "login_env defaults to on");

        let error = load_shell_overrides(&config("[shells]\nbash = ['bash.exe', '-lc']"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("absolute path string"), "{error}");
        let error = load_shell_overrides(&config("[shells]\ncmd = 'cmd.exe'"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown key 'cmd'"), "{error}");
    }

    #[test]
    fn shells_login_env_is_a_boolean_and_defaults_on() {
        let off = config("[shells]\nlogin_env = false\n");
        assert!(!load_shell_overrides(&off).unwrap().1);
        let on = config("[shells]\nlogin_env = true\n");
        assert!(load_shell_overrides(&on).unwrap().1);
        let error = load_shell_overrides(&config("[shells]\nlogin_env = 'yes'"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("must be a boolean"), "{error}");
    }

    #[test]
    fn mock_runtime_uses_a_frozen_shell_snapshot() {
        let user = UserConfig::from_parts(PathBuf::new(), config("system_prompt_file = false"));
        let runtime = RuntimeSettings::load(&user, /*mock_mode=*/ true).unwrap();
        assert_eq!(runtime.base_system(), kloop_core::context::BASE_SYSTEM);
        assert_eq!(
            runtime.shell_programs().as_ref(),
            &ShellPrograms::test_fixture()
        );
        assert!(runtime.shell_login_env.is_isolated());
        assert!(runtime.shell_warnings().is_empty());
    }

    #[test]
    fn tui_settings_default_to_auto_notifications_and_tab_status() {
        assert_eq!(
            load_tui_settings(&config("")).unwrap(),
            kloop_tui::TuiSettings::default()
        );
        assert_eq!(
            load_tui_settings(&config(
                "[tui]\nnotification = \"osc99\"\ntab_status = false"
            ))
            .unwrap(),
            kloop_tui::TuiSettings {
                notification: kloop_tui::NotificationMethod::Osc99,
                tab_status: false,
            }
        );
    }

    #[test]
    fn tui_settings_reject_unknown_methods_and_non_boolean_tab_status() {
        assert_eq!(
            load_tui_settings(&config("[tui]\nnotification = \"osascript\""))
                .unwrap_err()
                .to_string(),
            "tui.notification = \"osascript\" is not one of auto, bell, osc9, osc99, osc777, off"
        );
        assert_eq!(
            load_tui_settings(&config("[tui]\ntab_status = \"yes\""))
                .unwrap_err()
                .to_string(),
            "tui.tab_status must be a boolean"
        );
    }

    #[test]
    fn system_prompt_defaults_to_builtin() {
        assert_eq!(
            load_system_prompt(&config(""), Path::new("config.toml")).unwrap(),
            kloop_core::context::BASE_SYSTEM
        );
    }

    #[test]
    fn system_prompt_file_rejects_blank_paths_and_non_strings() {
        for value in [
            "''",
            "'   '",
            "'　'",
            "'''\n\t\n'''",
            "true",
            "1",
            "[]",
            "{}",
        ] {
            assert_eq!(
                load_system_prompt(
                    &config(&format!("system_prompt_file = {value}")),
                    Path::new("config.toml")
                )
                .unwrap_err()
                .to_string(),
                "system_prompt_file must be a non-blank path string",
                "accepted: {value}"
            );
        }
    }

    #[tokio::test]
    async fn missing_project_policy_revokes_a_loaded_live_grant() {
        let base = std::env::temp_dir().join(format!(
            "kloop-project-policy-revoke-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let cwd = base.join("workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        let project_id = WorkspaceIdentity::resolve(&cwd)
            .project_id()
            .unwrap()
            .clone();
        let store = Arc::new(ProjectStore::new(base.join(".kloop")));
        let additions =
            kloop_core::permissions::ProjectAllowRules::parse(&["bash(cargo test *)".to_string()])
                .unwrap();
        kloop_core::permissions::ProjectPermissionWriter::append_allow(
            store.as_ref(),
            project_id.clone(),
            additions,
        )
        .await
        .unwrap();
        let registry = Arc::new(ProjectPolicyRegistry::default());
        let notify: kloop_tui::NoteFn = Arc::new(|_| {});
        let first = load_project_permission_policy(&store, &registry, project_id.clone(), &notify);
        assert_eq!(first.snapshot().revision, 1);

        std::fs::remove_file(store.policy_path(&project_id)).unwrap();
        let reloaded = load_project_permission_policy(&store, &registry, project_id, &notify);
        assert!(Arc::ptr_eq(&first, &reloaded));
        assert_eq!(
            reloaded.snapshot(),
            kloop_core::permissions::ProjectPolicySnapshot::empty()
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn unreadable_project_policy_names_why_in_the_warning() {
        let base = std::env::temp_dir().join(format!(
            "kloop-project-policy-invalid-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let cwd = base.join("workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        let project_id = WorkspaceIdentity::resolve(&cwd)
            .project_id()
            .unwrap()
            .clone();
        let store = Arc::new(ProjectStore::new(base.join(".kloop")));
        let additions =
            kloop_core::permissions::ProjectAllowRules::parse(&["bash(cargo test *)".to_string()])
                .unwrap();
        kloop_core::permissions::ProjectPermissionWriter::append_allow(
            store.as_ref(),
            project_id.clone(),
            additions,
        )
        .await
        .unwrap();
        // 键名改版前写下的文件:`projectId` 而不是 `project_id`。
        let path = store.policy_path(&project_id);
        let hint = format!("  full report: kloop --check-permissions {project_id}");
        let stale = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\"project_id\"", "\"projectId\"");
        std::fs::write(&path, stale).unwrap();

        let notes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&notes);
        let notify: kloop_tui::NoteFn = Arc::new(move |note| {
            sink.lock().unwrap().push(note.to_string());
        });
        let registry = Arc::new(ProjectPolicyRegistry::default());
        let policy = load_project_permission_policy(&store, &registry, project_id, &notify);

        assert_eq!(
            policy.snapshot(),
            kloop_core::permissions::ProjectPolicySnapshot::empty()
        );
        let notes = notes.lock().unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("invalid project permission policy: unknown field (line "),
            "{}",
            notes[0]
        );
        // 警告记号让前端醒目显示；修法写明是哪个文件、怎么办。
        assert!(
            kloop_core::event::is_warning_note(&notes[0]),
            "{}",
            notes[0]
        );
        assert!(!notes[0].contains("projectId"), "{}", notes[0]);
        assert!(notes[0].lines().any(|line| line == hint), "{}", notes[0]);
        assert!(
            notes[0].contains(&format!(
                "\n  file: {}",
                kloop_core::paths::shell_path(&path)
            )),
            "{}",
            notes[0]
        );
        assert!(notes[0].contains("fix the file by hand, or delete it"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn scheduler_identity_is_shared_by_a_git_repository_and_its_worktree() {
        let root =
            std::env::temp_dir().join(format!("kloop-scheduler-project-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repository = root.join("repository");
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&repository).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let status = kloop_core::git::hermetic_command(cwd)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&repository, &["init", "-q"]);
        git(
            &repository,
            &[
                "-c",
                "user.name=kloop",
                "-c",
                "user.email=kloop@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        );
        git(
            &repository,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "scheduler-test",
                worktree.to_str().unwrap(),
            ],
        );

        let base_identity = WorkspaceIdentity::resolve(&repository);
        let worktree_identity = WorkspaceIdentity::resolve(&worktree);
        assert_eq!(base_identity.project_id(), worktree_identity.project_id());
        let base_key = base_identity.scheduler_key();
        assert_eq!(base_key, worktree_identity.scheduler_key());
        assert_eq!(base_key, base_identity.session_partition().as_str());
        assert_eq!(base_key.len(), 28);
        assert_eq!(
            base_identity.partition_anchor(),
            repository.join(".git").canonicalize().unwrap().as_path()
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn config_snapshot_uses_global_policy_and_ignores_cwd_config() {
        let base =
            std::env::temp_dir().join(format!("kloop-global-snapshot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cwd_a = base.join("a");
        let cwd_b = base.join("b");
        std::fs::create_dir_all(cwd_a.join(".kloop")).unwrap();
        std::fs::create_dir_all(cwd_b.join(".kloop")).unwrap();
        std::fs::write(cwd_a.join(".kloop/config.toml"), "not valid toml = [").unwrap();
        std::fs::write(
            cwd_b.join(".kloop/config.toml"),
            "[sandbox]\nallow_network = false\ntrust_sandboxed = true\n",
        )
        .unwrap();
        let root = config(
            r#"
model = "secret-model"
[model_providers.secret]
wire_api = "responses"
auth_header = { Authorization = "Bearer SENTINEL-PROVIDER" }
[permissions]
deny = ["bash(secret *)"]
[[hooks]]
event = "pre_turn"
command = ["SENTINEL-HOOK"]
[sandbox]
allow_network = true
trust_sandboxed = false
[mcp.servers.remote]
url = "https://mcp.example.test"
http_headers = { X-Api-Key = "SENTINEL-MCP" }
"#,
        );
        let config = UserConfig::from_parts(base.join("home/.kloop/config.toml"), root);
        let runtime = RuntimeSettings::load(&config, /*mock_mode=*/ false).unwrap();
        let args = crate::args::parse_args(&[]).unwrap();
        let provider = ResolvedProviderSettings::mock();

        let snapshot_a = server_config_snapshot(&args, &cwd_a, &provider, &runtime).unwrap();
        let snapshot_b = server_config_snapshot(&args, &cwd_b, &provider, &runtime).unwrap();

        let mut normalized_a = snapshot_a.clone();
        normalized_a.cwd = snapshot_b.cwd.clone();
        assert_eq!(normalized_a, snapshot_b);
        assert!(snapshot_a.sandbox.allow_network);
        assert!(!snapshot_a.sandbox.auto_allow);
        let wire = serde_json::to_string(&snapshot_a).unwrap();
        for secret in [
            "secret-model",
            "SENTINEL-PROVIDER",
            "bash(secret *)",
            "SENTINEL-HOOK",
            "SENTINEL-MCP",
        ] {
            assert!(!wire.contains(secret), "config/read leaked {secret}");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn sandbox_denies_private_state_tree_reads_and_writes() {
        if kloop_core::sandbox::availability().is_err()
            || matches!(
                std::env::var("KLOOP_SANDBOX").ok().as_deref(),
                Some("off") | Some("0") | Some("false")
            )
        {
            return;
        }
        let base =
            std::env::temp_dir().join(format!("kloop-global-sandbox-deny-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let config_path = base.join("home/.kloop/config.toml");
        let private_state_root = config_path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&private_state_root).unwrap();
        let config = UserConfig::from_parts(config_path, toml::Table::new());
        let runtime = RuntimeSettings::load(&config, /*mock_mode=*/ false).unwrap();
        let args = crate::args::parse_args(&[]).unwrap();

        let offload = private_state_root.join("projects/v1/p1_test/offload");
        let policy = build_sandbox_for_home(
            &args,
            &private_state_root,
            &runtime,
            &offload,
            Some(&base.join("home")),
            |_| {},
        )
        .unwrap()
        .unwrap();

        assert!(
            policy
                .writable_roots
                .iter()
                .any(|root| root.root == private_state_root)
        );
        assert_eq!(policy.credential_home, Some(base.join("home")));
        for name in [".ssh", ".aws", ".gnupg"] {
            let root = base.join("home").join(name);
            assert!(policy.denied_read_paths.contains(&root));
            assert!(policy.denied_write_paths.contains(&root));
        }
        assert!(policy.denied_read_paths.contains(&private_state_root));
        assert!(policy.denied_write_paths.contains(&private_state_root));
        // The offload store is the one read-back inside the denied tree: it holds
        // the model's own oversized tool output, not credentials. Writes there are
        // still denied along with the rest of the store.
        assert!(policy.allowed_read_paths.contains(&offload));
        assert!(!policy.denied_write_paths.contains(&offload));
        let (_, params) = kloop_core::sandbox::seatbelt_profile(&policy);
        assert!(
            params
                .iter()
                .any(|(key, path)| key.starts_with("DENIED_READ_") && path == &private_state_root)
        );
        assert!(
            params
                .iter()
                .any(|(key, path)| key.starts_with("DENIED_WRITE_") && path == &private_state_root)
        );
        let _ = std::fs::remove_dir_all(base);
    }

    /// A read deny alone is a `mv` away from being bypassed: denies match by
    /// path, so a shell that can still *write* inside the denied tree moves the
    /// file out and reads it under its new name. The pairing is two hand-written
    /// lines in `build_sandbox`; this is the invariant that keeps a third read
    /// deny from being added without its write half.
    #[test]
    fn every_read_deny_is_covered_by_a_write_deny() {
        if kloop_core::sandbox::availability().is_err()
            || matches!(
                std::env::var("KLOOP_SANDBOX").ok().as_deref(),
                Some("off") | Some("0") | Some("false")
            )
        {
            return;
        }
        let base = std::env::temp_dir().join(format!("kloop-deny-pairing-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let config_path = base.join("home/.kloop/config.toml");
        let private_state_root = config_path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&private_state_root).unwrap();
        let config = UserConfig::from_parts(config_path, toml::Table::new());
        let runtime = RuntimeSettings::load(&config, /*mock_mode=*/ false).unwrap();
        let args = crate::args::parse_args(&[]).unwrap();
        let offload = private_state_root.join("projects/v1/p1_test/offload");
        let policy = build_sandbox_for_home(
            &args,
            &private_state_root,
            &runtime,
            &offload,
            Some(&base.join("home")),
            |_| {},
        )
        .unwrap()
        .unwrap();

        assert!(!policy.denied_read_paths.is_empty());
        let uncovered: Vec<&std::path::PathBuf> = policy
            .denied_read_paths
            .iter()
            .filter(|read| {
                !policy
                    .denied_write_paths
                    .iter()
                    .any(|write| read.starts_with(write))
            })
            .collect();
        assert_eq!(
            uncovered,
            Vec::<&std::path::PathBuf>::new(),
            "read-denied paths with no write deny over them: a `mv` out of the tree reads them"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn native_skills_snapshot_omits_commands_and_bodies() {
        let base = std::env::temp_dir().join(format!("kloop-native-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let skill_dir = base.join(".kloop").join("skills").join("review");
        let command_dir = base.join(".kloop").join("commands");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::create_dir_all(&command_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\ndescription: Review changes\ncontext: fork\n---\nSECRET BODY",
        )
        .unwrap();
        std::fs::write(command_dir.join("deploy.md"), "# Deploy\n\nSECRET COMMAND").unwrap();

        let snapshot = server_skills_snapshot(&base);
        let review = snapshot
            .skills
            .iter()
            .find(|skill| skill.name == "review")
            .unwrap();
        assert_eq!(
            review,
            &SkillInfo {
                name: "review".into(),
                description: "Review changes".into(),
                path: skill_dir.join("SKILL.md").to_string_lossy().to_string(),
                scope: SkillScope::Project,
                context: ServerSkillContext::Fork,
                model: None,
            }
        );
        assert!(!snapshot.skills.iter().any(|skill| skill.name == "deploy"));
        // A builtin is listed too, under its own scope and with no file to open.
        let builtin = snapshot
            .skills
            .iter()
            .find(|skill| skill.name == "code-review")
            .expect("builtins are listed");
        assert_eq!(builtin.scope, SkillScope::Builtin);
        assert_eq!(builtin.path, "");
        let wire = serde_json::to_string(&snapshot).unwrap();
        assert!(!wire.contains("SECRET BODY"));
        assert!(!wire.contains("SECRET COMMAND"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn agent_types_parse_fields_and_reject_malformed() {
        assert!(load_agent_types(&toml::Table::new()).unwrap().is_empty());
        assert!(
            load_agent_types(&config("[permissions]\nallow = []\n"))
                .unwrap()
                .is_empty()
        );

        let root = config(
            "[agents.researcher]\n\
             description = \"Searches the codebase.\"\n\
             system = \"You research.\"\n\
             model = \"claude-haiku-4-5\"\n\
             tools = [\"grep\", \"read_file\"]\n\
             \n\
             [agents.reviewer]\n\
             description = \"Reviews a diff.\"\n",
        );
        let types = load_agent_types(&root).unwrap();
        assert_eq!(types.len(), 2);
        let researcher = types
            .iter()
            .find(|agent| agent.name == "researcher")
            .unwrap();
        assert_eq!(
            (
                researcher.description.as_str(),
                researcher.system.as_deref(),
                researcher.model.as_deref(),
                researcher.tools.clone(),
            ),
            (
                "Searches the codebase.",
                Some("You research."),
                Some("claude-haiku-4-5"),
                Some(vec!["grep".to_string(), "read_file".to_string()]),
            )
        );
        let reviewer = types.iter().find(|agent| agent.name == "reviewer").unwrap();
        assert_eq!(reviewer.system, None);
        assert_eq!(reviewer.model, None);
        assert_eq!(reviewer.tools, None);

        for bad in [
            "[agents.x]\n",
            "[agents.x]\ndescription = 3\n",
            "[agents.x]\ndescription = \"d\"\nmodel = 5\n",
            "[agents.x]\ndescription = \"d\"\nmodel = \"  \"\n",
            "[agents.x]\ndescription = \"d\"\ntools = \"grep\"\n",
            "[agents.x]\ndescription = \"d\"\ntools = [3]\n",
            "[agents.x]\ndescription = \"d\"\nprompt = \"p\"\n",
            "agents = 3\n",
        ] {
            assert!(load_agent_types(&config(bad)).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn skills_discovery_applies_precedence_and_warns_on_malformed() {
        let base = std::env::temp_dir().join(format!("kloop-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join(".kloop").join("skills");
        let global = base.join("home").join(".kloop").join("skills");
        let write_skill = |root: &Path, name: &str, body: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), body).unwrap();
        };
        // `commit` in both scopes: the project one must win. A global-only
        // `review`. A malformed skill (no description) warns and is skipped. A
        // directory without a SKILL.md is ignored.
        write_skill(
            &project,
            "commit",
            "---\ndescription: project commit\n---\nproject body",
        );
        write_skill(
            &global,
            "commit",
            "---\ndescription: global commit\n---\nglobal body",
        );
        write_skill(
            &global,
            "review",
            "---\ndescription: review a diff\n---\nreview body",
        );
        write_skill(&global, "broken", "no frontmatter here");
        std::fs::create_dir_all(global.join("empty-dir")).unwrap();

        let (skills, warnings) = skills_from_roots(&[project.clone(), global.clone()]);

        let by_name = |n: &str| skills.iter().find(|s| s.name == n).unwrap();
        assert_eq!(
            skills.len(),
            2,
            "commit deduped, broken skipped: {skills:?}"
        );
        assert_eq!(by_name("commit").description, "project commit");
        assert_eq!(by_name("commit").body, "project body");
        assert_eq!(
            by_name("commit").dir,
            project.join("commit").display().to_string()
        );
        assert_eq!(by_name("review").description, "review a diff");
        assert_eq!(
            warnings.len(),
            1,
            "only the malformed skill warns: {warnings:?}"
        );
        assert!(warnings[0].contains("broken") && warnings[0].contains("frontmatter"));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Builtins (plan 119) join the registry behind whatever was discovered: a
    /// same-named skill on disk replaces the shipped one, and the rest still
    /// load. The replacement is silent, like project-over-global.
    #[test]
    fn a_discovered_skill_replaces_the_builtin_of_the_same_name() {
        let mine = Skill {
            name: "code-review".into(),
            description: "my own review".into(),
            body: "mine".into(),
            dir: "/p/.kloop/skills/code-review".into(),
            ..Default::default()
        };
        let merged = merge_first_wins(vec![mine], kloop_core::skills::builtin());
        let review: Vec<&Skill> = merged.iter().filter(|s| s.name == "code-review").collect();
        assert_eq!(review.len(), 1, "no duplicate name: {merged:?}");
        assert_eq!(review[0].description, "my own review");
        assert_eq!(review[0].source, SkillSource::Skill);

        // Nothing discovered: the builtins are the whole registry.
        let only_builtins = merge_first_wins(Vec::new(), kloop_core::skills::builtin());
        assert!(
            only_builtins
                .iter()
                .any(|s| s.name == "code-review" && s.source == SkillSource::Builtin)
        );
    }

    #[test]
    fn commands_discovery_reads_single_files_with_precedence() {
        let base = std::env::temp_dir().join(format!("kloop-commands-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join(".kloop").join("commands");
        let global = base.join("home").join(".kloop").join("commands");
        let write = |root: &Path, file: &str, body: &str| {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join(file), body).unwrap();
        };
        // `deploy` in both scopes: the project one wins. A global-only `note`
        // whose description falls back to its first line. A malformed command
        // (unparseable frontmatter) warns and is skipped. A non-`.md` file and a
        // subdirectory (namespaces deferred) are ignored.
        write(
            &project,
            "deploy.md",
            "---\ndescription: project deploy\n---\nbody",
        );
        write(
            &global,
            "deploy.md",
            "---\ndescription: global deploy\n---\nbody",
        );
        write(&global, "note.md", "# Jot a note\n\nDetails.");
        write(&global, "broken.md", "---\nnot: [valid\n---\nbody");
        write(&global, "readme.txt", "ignored, not markdown");
        std::fs::create_dir_all(global.join("sub")).unwrap();
        std::fs::write(global.join("sub").join("nested.md"), "nested").unwrap();

        let (commands, warnings) = commands_from_roots(&[project.clone(), global.clone()]);

        let by_name = |n: &str| commands.iter().find(|c| c.name == n).unwrap();
        assert_eq!(
            commands.len(),
            2,
            "deploy deduped, broken skipped: {commands:?}"
        );
        assert_eq!(by_name("deploy").description, "project deploy");
        assert_eq!(
            by_name("deploy").source,
            kloop_core::skills::SkillSource::Command
        );
        assert_eq!(by_name("note").description, "Jot a note");
        assert_eq!(
            warnings.len(),
            1,
            "only the malformed command warns: {warnings:?}"
        );
        assert!(warnings[0].contains("broken.md"));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Discovery reads project and home files that may be FIFOs, links into
    /// devices, or runaway large files; `--headless` / `--serve` reach them
    /// before any interactive trust question. Each bad entry warns and is
    /// skipped, and the valid entries around it still load.
    #[cfg(unix)]
    #[test]
    fn discovery_skips_fifos_oversized_files_and_directory_links() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("kloop-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let skills = base.join("skills");
        let commands = base.join("commands");
        let mkfifo = |path: &Path| {
            let status = std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .expect("mkfifo is part of POSIX");
            assert!(status.success(), "mkfifo failed for {}", path.display());
        };
        let big_file = |path: &Path| {
            std::fs::File::create(path)
                .unwrap()
                .set_len(MAX_DISCOVERY_FILE_BYTES as u64 + 1)
                .unwrap();
        };

        let skill_dir = skills.join("ok");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\ndescription: ok skill\n---\nbody",
        )
        .unwrap();
        let fifo_skill = skills.join("fifo");
        std::fs::create_dir_all(&fifo_skill).unwrap();
        mkfifo(&fifo_skill.join("SKILL.md"));
        let big_skill = skills.join("big");
        std::fs::create_dir_all(&big_skill).unwrap();
        big_file(&big_skill.join("SKILL.md"));
        let target = base.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let linked_skill = skills.join("linked");
        std::fs::create_dir_all(&linked_skill).unwrap();
        symlink(&target, linked_skill.join("SKILL.md")).unwrap();
        let device_skill = skills.join("device");
        std::fs::create_dir_all(&device_skill).unwrap();
        symlink("/dev/null", device_skill.join("SKILL.md")).unwrap();

        let (loaded, warnings) = skills_from_roots(std::slice::from_ref(&skills));
        assert_eq!(loaded.len(), 1, "{loaded:?}");
        assert_eq!(loaded[0].name, "ok");
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        for (path, reason) in [
            ("fifo/SKILL.md", "not a regular file"),
            ("big/SKILL.md", "over the"),
            ("linked/SKILL.md", "not a regular file"),
            ("device/SKILL.md", "not a regular file"),
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|warning| warning.contains(path) && warning.contains(reason)),
                "missing warning for {path}: {warnings:?}"
            );
        }

        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(commands.join("ok.md"), "# Deploy\n\nbody").unwrap();
        mkfifo(&commands.join("fifo.md"));
        big_file(&commands.join("big.md"));
        std::fs::create_dir_all(commands.join("dir.md")).unwrap();
        symlink("/dev/null", commands.join("device.md")).unwrap();

        let (loaded, warnings) = commands_from_roots(std::slice::from_ref(&commands));
        assert_eq!(loaded.len(), 1, "{loaded:?}");
        assert_eq!(loaded[0].name, "ok");
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        for path in ["fifo.md", "big.md", "dir.md", "device.md"] {
            assert!(
                warnings.iter().any(|warning| warning.contains(path)),
                "missing warning for {path}: {warnings:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn merge_first_wins_lets_skills_win_on_name_collision() {
        let skill = |name: &str| Skill {
            name: name.into(),
            description: format!("skill {name}"),
            source: kloop_core::skills::SkillSource::Skill,
            ..Default::default()
        };
        let command = |name: &str| Skill {
            name: name.into(),
            description: format!("command {name}"),
            source: kloop_core::skills::SkillSource::Command,
            ..Default::default()
        };
        let merged = merge_first_wins(
            vec![skill("commit")],
            vec![command("commit"), command("deploy")],
        );
        // `commit` keeps the skill (the command is dropped); `deploy` is added.
        assert_eq!(merged.len(), 2);
        let by_name = |n: &str| merged.iter().find(|s| s.name == n).unwrap();
        assert_eq!(by_name("commit").description, "skill commit");
        assert_eq!(
            by_name("commit").source,
            kloop_core::skills::SkillSource::Skill
        );
        assert_eq!(
            by_name("deploy").source,
            kloop_core::skills::SkillSource::Command
        );
    }

    #[test]
    fn sandbox_settings_parse_defaults_and_reject_unknown_keys() {
        let settings = load_sandbox_settings(&toml::Table::new()).unwrap();
        assert!(settings.enabled);
        assert!(!settings.allow_network);
        assert!(settings.writable_roots.is_empty());
        assert!(settings.trust_sandboxed);
        assert!(settings.writable_cache);
        assert!(
            load_sandbox_settings(&config("[permissions]\nallow = []\n"))
                .unwrap()
                .enabled
        );

        let settings = load_sandbox_settings(&config(
            "[sandbox]\nenabled = true\nallow_network = true\nwritable_roots = [\"/opt/data\"]\n",
        ))
        .unwrap();
        assert!(settings.enabled);
        assert!(settings.allow_network);
        assert_eq!(settings.writable_roots, vec![PathBuf::from("/opt/data")]);

        assert!(
            !load_sandbox_settings(&config("[sandbox]\nenabled = false\n"))
                .unwrap()
                .enabled
        );
        assert!(
            !load_sandbox_settings(&config("[sandbox]\ntrust_sandboxed = false\n"))
                .unwrap()
                .trust_sandboxed
        );
        assert!(
            !load_sandbox_settings(&config("[sandbox]\nwritable_cache = false\n"))
                .unwrap()
                .writable_cache
        );

        for bad in [
            "[sandbox]\nenabled = \"yes\"\n",
            "[sandbox]\nallow_network = 1\n",
            "[sandbox]\nwritable_roots = \"/opt\"\n",
            "[sandbox]\nwritable_roots = [1]\n",
            "[sandbox]\ntrust_sandboxed = \"on\"\n",
            "[sandbox]\nwritable_cache = \"off\"\n",
            // Removed by plan 283: an unknown key like any other.
            "[sandbox]\nescalate = false\n",
            "[sandbox]\nnetwork = true\n",
            "sandbox = true\n",
        ] {
            assert!(
                load_sandbox_settings(&config(bad)).is_err(),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn request_reduction_defaults_on_and_only_a_boolean_turns_it_off() {
        assert!(load_request_reduction(&config("")).unwrap());
        assert!(load_request_reduction(&config("[context]\n")).unwrap());
        assert!(
            !load_request_reduction(&config("[context]\nrequest_reduction = false\n")).unwrap()
        );
        for bad in [
            "context = false\n",
            "[context]\nrequest_reduction = \"off\"\n",
            "[context]\nwindow = 1\n",
        ] {
            assert!(
                load_request_reduction(&config(bad)).is_err(),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn program_config_rejects_unknown_and_nonpositive_limits() {
        for bad in [
            "program = false\n",
            "[program]\nmax_agents = 0\n",
            "[program]\nmax_concurrency = 0\n",
            "[program]\nmemory_mb = \"large\"\n",
            "[program]\nmemory_mb = 9223372036854775807\n",
            "[program]\nstack_kb = 9223372036854775807\n",
            "[program]\nunknown = 1\n",
        ] {
            assert!(
                load_program_limits(&config(bad)).is_err(),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn program_config_loads_agent_concurrency_limit() {
        let limits = load_program_limits(&config(
            "[program]\nmax_agents = 20\nmax_concurrency = 3\nmax_items = 40\n",
        ))
        .unwrap();
        assert_eq!(limits.max_agents, 20);
        assert_eq!(limits.max_concurrency, 3);
        assert_eq!(limits.max_items_per_call, 40);
    }

    #[test]
    fn permission_config_keeps_global_constraints_and_rejects_legacy_allow() {
        assert_eq!(
            parse_permission_rules(&toml::Table::new()).unwrap(),
            PermissionRules::default()
        );

        let rules = parse_permission_rules(&config(
            "[permissions]\ndeny = [\"bash(git push *)\"]\nask = [\"web_fetch\"]\n",
        ))
        .unwrap();
        assert_eq!(
            rules,
            PermissionRules {
                allow: vec![],
                deny: vec!["bash(git push *)".into()],
                ask: vec!["web_fetch".into()],
            }
        );

        for bad in [
            "[permissions]\nallow = []\n",
            "[permissions]\nallow = [\"do-not-echo-this\"]\n",
            "[permissions]\nunknown = []\n",
            "permissions = false\n",
        ] {
            let error = parse_permission_rules(&config(bad)).expect_err("accepted legacy config");
            assert!(!error.to_string().contains("do-not-echo-this"));
        }
    }

    #[test]
    fn load_hooks_full_round_trip() {
        assert_eq!(load_hooks(&toml::Table::new()).unwrap(), vec![]);
        assert_eq!(
            load_hooks(&config("[permissions]\nallow = []\n")).unwrap(),
            vec![]
        );

        let root = config(
            r#"
[[hooks]]
event = "pre_tool"
command = ["./guard.sh", "--strict"]
matcher = "bash"
timeout_ms = 5000

[[hooks]]
event = "post_turn"
command = ["notify-send"]

[[hooks]]
event = "subagent_stop"
command = ["./audit.sh"]
matcher = "reviewer"
"#,
        );
        assert_eq!(
            load_hooks(&root).unwrap(),
            vec![
                HookDef {
                    event: HookEvent::PreTool,
                    command: vec!["./guard.sh".into(), "--strict".into()],
                    matcher: Some("bash".into()),
                    timeout_ms: 5000,
                },
                HookDef {
                    event: HookEvent::PostTurn,
                    command: vec!["notify-send".into()],
                    matcher: None,
                    timeout_ms: kloop_core::hooks::DEFAULT_TIMEOUT_MS,
                },
                // On a sub-agent event the matcher is the agent TYPE, not a
                // tool name; it used to be rejected here, so the filter plan 17
                // asked for could not be configured at all.
                HookDef {
                    event: HookEvent::SubagentStop,
                    command: vec!["./audit.sh".into()],
                    matcher: Some("reviewer".into()),
                    timeout_ms: kloop_core::hooks::DEFAULT_TIMEOUT_MS,
                },
            ]
        );
    }

    #[test]
    fn load_hooks_rejects_malformed_entries() {
        for (tag, bad) in [
            ("noevent", "[[hooks]]\ncommand = [\"x\"]\n"),
            (
                "badevent",
                "[[hooks]]\nevent = \"on_tool\"\ncommand = [\"x\"]\n",
            ),
            ("nocmd", "[[hooks]]\nevent = \"pre_tool\"\n"),
            (
                "emptycmd",
                "[[hooks]]\nevent = \"pre_tool\"\ncommand = []\n",
            ),
            (
                "cmdstr",
                "[[hooks]]\nevent = \"pre_tool\"\ncommand = \"x\"\n",
            ),
            (
                "turnmatcher",
                "[[hooks]]\nevent = \"pre_turn\"\ncommand = [\"x\"]\nmatcher = \"bash\"\n",
            ),
            (
                "badtimeout",
                "[[hooks]]\nevent = \"pre_tool\"\ncommand = [\"x\"]\ntimeout_ms = -1\n",
            ),
            (
                "unknownkey",
                "[[hooks]]\nevent = \"pre_tool\"\ncommand = [\"x\"]\nwhen = \"always\"\n",
            ),
            ("section", "hooks = false\n"),
        ] {
            assert!(load_hooks(&config(bad)).is_err(), "{tag} should fail");
        }
    }
}
