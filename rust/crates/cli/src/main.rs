//! kloop CLI entry point: parse argv, wire the process-stable state (MCP/web
//! tool sources, project context, sandbox, agent types, skills), then dispatch
//! to the server, the TUI, or the plain REPL. Config assembly lives in
//! [`startup`], argument/session handling in [`args`], the plain frontend in
//! [`plain`], with its renderer and interactions in [`ui`].

mod args;
mod context;
mod headless;
mod image;
mod mcp;
mod mcp_auth;
mod plain;
mod private_store;
mod project_store;
mod provider_config;
mod startup;
mod trust;
mod ui;
mod user_config;
mod web;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::Context;
use anyhow::Result;
use tokio_util::sync::CancellationToken;

use kloop_core::history::History;
use kloop_core::project::WorkspaceIdentity;
use kloop_core::skills::Skill;
use kloop_core::tools::ToolSource;
use kloop_core::tools::tool_merge_warnings;
use kloop_protocol::ContentBlock;
use kloop_server::SkillsReader;
use kloop_server::SkillsSnapshot;

use crate::args::CliArgs;
use crate::args::PermissionCheck;
use crate::args::list_sessions;
use crate::args::open_history;
use crate::args::parse_args;
use crate::args::version_string;
use crate::provider_config::ResolvedProviderSettings;
use crate::startup::RuntimeSettings;
use crate::startup::WorkspaceSetup;
use crate::startup::config_from_settings;
use crate::startup::finalize_session_config;
use crate::startup::prepare_workspace;
use crate::startup::server_config_snapshot;
use crate::startup::server_skills_snapshot;
use kloop_core::session_store::SessionDirs;
use kloop_core::session_store::SessionStore;

/// `kloop mcp <subcommand>`. Only `login <server-name>` exists today (interactive
/// OAuth for a remote server); logout/list are noted as future work in the plan.
async fn mcp_subcommand(args: &[String]) -> Result<ExitCode> {
    const USAGE: &str = "usage: kloop mcp login <server-name>";
    match args.first().map(String::as_str) {
        Some("login") => match args.get(1) {
            Some(name) if !name.starts_with('-') && args.len() == 2 => {
                mcp_auth::run_login(name).await?;
                Ok(ExitCode::SUCCESS)
            }
            _ => anyhow::bail!("{USAGE}"),
        },
        Some(other) => {
            anyhow::bail!("unknown `kloop mcp` subcommand '{other}' ({USAGE})")
        }
        None => anyhow::bail!("{USAGE}"),
    }
}

fn server_skills_reader(args: &CliArgs) -> SkillsReader {
    if args.mock {
        Arc::new(|cwd| {
            Ok(SkillsSnapshot {
                cwd: cwd.to_string_lossy().to_string(),
                skills: Vec::new(),
                warnings: Vec::new(),
            })
        })
    } else {
        Arc::new(|cwd| Ok(server_skills_snapshot(cwd)))
    }
}

/// Process-global state: resolved once, before any front-end owns the terminal,
/// and shared by every session — server mode's threads included. The MCP
/// lifecycle owner rides alongside rather than inside, because it outlives the
/// front-end these are handed to and must bring the transports down last.
struct ProcessState {
    provider: Arc<ResolvedProviderSettings>,
    runtime: Arc<RuntimeSettings>,
    tool_sources: Vec<Arc<dyn ToolSource>>,
    mcp_statuses: Vec<kloop_server::McpServerStatus>,
    /// Where background OAuth warnings (a token that could not be persisted)
    /// go. The TUI installs its transcript channel before MCP connects; the
    /// other front-ends keep the stderr note.
    oauth_notes: mcp_auth::NoteSink,
    /// Set by the TUI path (connect after the terminal owns the screen) and by
    /// `--plain` (connect after the trust question); every other front-end
    /// connects before it starts.
    mcp_startup: Option<mcp::McpStartup>,
}

impl ProcessState {
    async fn load(args: &CliArgs) -> Result<(Self, mcp::McpLifecycleOwner)> {
        // Parse the one user config once, then resolve every process-global piece
        // from that snapshot. --mock stays hermetic: UserConfig neither resolves
        // HOME nor reads config/provider environment variables.
        let user_config = user_config::UserConfig::load(args.mock)?;
        let provider = Arc::new(provider_config::load(args.mock, user_config.table())?);
        let runtime = Arc::new(RuntimeSettings::load(&user_config, args.mock)?);
        for warning in runtime.shell_warnings() {
            eprint_note(warning);
        }
        // MCP servers connect once per process and are shared into every
        // Config — including all server-mode threads. --mock stays hermetic: no
        // child processes, no network-backed tools. The TUI defers the
        // handshakes so it can paint its banner and a progress line first;
        // plain/headless/serve have nothing to show until the catalog settles.
        let oauth_notes = mcp_auth::NoteSink::default();
        let (tool_sources, mcp_statuses, mcp_lifecycle, mcp_startup) = if args.mock {
            (
                Vec::new(),
                Vec::new(),
                mcp::McpLifecycleOwner::default(),
                None,
            )
        } else {
            let warn = |s: &str| eprint_note(s);
            // Web tools ride the same ToolSource seam, registered before MCP so
            // a colliding MCP tool name loses (and is warned about).
            let web_cfg = web::load_web_config(user_config.table())?;
            let mut sources: Vec<Arc<dyn ToolSource>> = Vec::new();
            sources.extend(web::build_web_source(&web_cfg, &warn));
            let servers = mcp::load_mcp_servers(user_config.table())?;
            // `--serve` and `--headless` never ask the trust question (whoever
            // starts them owns that call), so they connect now. `--plain` does
            // ask, later than this, so its servers stay planned until then — a
            // declined directory must not have started one.
            if args.serve || args.headless {
                let mcp::McpConnections {
                    sources: mcp_sources,
                    statuses,
                    lifecycle,
                } = mcp::connect_servers(servers, &warn, oauth_notes.clone()).await?;
                sources.extend(mcp_sources);
                for warning in tool_merge_warnings(
                    &sources,
                    runtime.defer_threshold(),
                    runtime.shell_programs(),
                ) {
                    warn(&warning);
                }
                (sources, statuses, lifecycle, None)
            } else if servers.is_empty() {
                // No MCP servers: nothing to defer, so no startup gate either.
                (sources, Vec::new(), mcp::McpLifecycleOwner::default(), None)
            } else {
                let startup = mcp::McpStartup::plan(servers, oauth_notes.clone())?;
                let lifecycle = startup.lifecycle();
                // The merge warnings need the settled catalogs, so each
                // front-end runs them after connecting; here the sources are
                // only planned.
                sources.extend(startup.sources());
                (sources, Vec::new(), lifecycle, Some(startup))
            }
        };
        Ok((
            Self {
                provider,
                runtime,
                tool_sources,
                mcp_statuses,
                oauth_notes,
                mcp_startup,
            },
            mcp_lifecycle,
        ))
    }

    /// Connect the planned servers. The TUI does this from its startup task; the
    /// plain REPL does it after the trust question, so an untrusted directory
    /// never gets as far as spawning one. The planned sources become ready in
    /// place, so no `Config` rebuild is needed.
    async fn connect_deferred_mcp(&mut self) -> Result<()> {
        if let Some(startup) = self.mcp_startup.take() {
            let warn = |s: &str| eprint_note(s);
            startup.connect(&warn, None).await?;
        }
        let warn = |s: &str| eprint_note(s);
        for warning in tool_merge_warnings(
            &self.tool_sources,
            self.runtime.defer_threshold(),
            self.runtime.shell_programs(),
        ) {
            warn(&warning);
        }
        Ok(())
    }
}

/// The cwd-bound state a single-session front-end needs, built once. Server mode
/// never reaches here: it does the same work per thread, against that thread's
/// own cwd, inside [`serve_config_factory`].
struct SessionState {
    /// Resolved once for this cwd; trust, the session partition, the permission
    /// layer and the scheduler key all read this copy.
    identity: WorkspaceIdentity,
    project: context::GatheredContext,
    sandbox: Option<Arc<kloop_core::sandbox::SandboxPolicy>>,
    skills: Arc<Vec<Skill>>,
    history: History,
    session_id: String,
    session_route: kloop_core::provider_route::FrozenProviderRoute,
    session_dirs: SessionDirs,
    pending_images: Vec<ContentBlock>,
}

impl SessionState {
    /// `Ok(None)`: the resume picker was cancelled, so there is no session to
    /// open and nothing to run.
    fn open(
        args: &CliArgs,
        cwd: &std::path::Path,
        process: &ProcessState,
        session_store: &SessionStore,
        identity: WorkspaceIdentity,
    ) -> Result<Option<Self>> {
        let workspace = prepare_workspace(
            args,
            cwd,
            &process.runtime,
            session_store,
            &identity,
            &|warning| eprint_note(warning),
        )?;
        let Some((mut history, session_id)) = open_history(
            session_store,
            &workspace.session_dirs,
            &args.session,
            &process.provider.initial_route(),
        )?
        else {
            // The resume picker was cancelled: nothing was chosen, so there is
            // nothing to run.
            return Ok(None);
        };
        // Every session — fresh, resumed or forked — opens on the route a new
        // session would open on: `provider`/`model` as configured right now.
        // A `/provider` switch belongs to the conversation that ran it, not to
        // the file it left behind, so reopening re-asserts the configured
        // default and records the hop when it differs.
        let (session_route, reopened) = history
            .adopt_or_initialize_provider_route(&process.provider.initial_route())
            .map_err(anyhow::Error::new)?;
        if let Some(reopened) = &reopened {
            eprint_note(&reopened.to_string());
        }
        // `--image` files are read + validated once, up front, so a bad path fails
        // fast before any UI owns the terminal. They attach to the first user turn.
        let pending_images = if args.mock {
            if !args.images.is_empty() {
                eprintln!("\x1b[2m[--image ignored with --mock]\x1b[0m");
            }
            Vec::new()
        } else {
            image::load_images(&args.images)?
        };
        Ok(Some(Self {
            identity,
            project: workspace.project,
            sandbox: workspace.sandbox,
            skills: workspace.skills,
            history,
            session_id,
            session_route,
            session_dirs: workspace.session_dirs,
            pending_images,
        }))
    }
}

/// 把一条提示写到 stderr：警告（[`kloop_core::event::is_warning_note`]）用黄色粗体醒目显示，
/// 其余提示照旧是括起来的暗色文字。
pub(crate) fn eprint_note(note: &str) {
    if kloop_core::event::is_warning_note(note) {
        eprintln!("\x1b[1;33m{note}\x1b[0m");
    } else {
        eprintln!("\x1b[2m[{note}]\x1b[0m");
    }
}

/// `[env]` is applied here and nowhere else, because here is the only place
/// it can be: `set_var` is sound while the process is single-threaded, and the
/// runtime built on the next line is what ends that. The file wins over what
/// the shell exported — see `load_env_overrides`.
fn main() -> Result<ExitCode> {
    // Read argv as `OsString` here: a non-UTF-8 argument is reported by `run`
    // like any other bad input, instead of panicking on `std::env::args`.
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // A conservative scan rather than the real parser, which needs the
    // subcommand normalization that lives inside `run`. Erring towards "this
    // is --mock" only means declining to read the config, which --mock never
    // does anyway.
    if !arguments.iter().any(|arg| arg == "--mock") {
        for (name, value) in user_config::config_env() {
            // SAFETY: no second thread exists yet — the runtime below has not
            // been built, and nothing above this point spawns one.
            unsafe { std::env::set_var(name, value) };
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let result = runtime.block_on(run(arguments));
    // The process is done. A per-thread config build runs on the blocking pool,
    // and a blocking task cannot be aborted; the runtime's default drop would
    // wait for it. Give stragglers a bounded grace, then leave without them.
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_GRACE);
    result
}

/// How long process exit waits for blocking work that `run` left behind.
const RUNTIME_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

async fn run(arguments: Vec<std::ffi::OsString>) -> Result<ExitCode> {
    let mut raw = Vec::with_capacity(arguments.len());
    for argument in arguments {
        // The flag parser works on `String`; there is nothing to guess for a
        // path or prompt that is not UTF-8.
        let argument = argument
            .into_string()
            .map_err(|_| anyhow::anyhow!("command-line arguments must be valid UTF-8"))?;
        raw.push(argument);
    }
    // `kloop mcp …` is the one subcommand (OAuth login); everything else is
    // flag-shaped and goes through the flag parser.
    if raw.first().map(String::as_str) == Some("mcp") {
        return mcp_subcommand(&raw[1..]).await;
    }
    // `kloop app-server` is the positional entry the Tauri app launches for the
    // native agent protocol (plan 39): it is exactly `--serve`, so normalize it
    // and let the flag parser handle the rest (`app-server --mock`, etc.).
    if raw.first().map(String::as_str) == Some("app-server") {
        raw[0] = "--serve".into();
    }
    let args = parse_args(&raw)?;
    if args.help {
        print!("{}", args::help_text());
        return Ok(ExitCode::SUCCESS);
    }
    // Same one line the banner shows, so "which build is this" has an answer
    // that does not require starting a session (plan 161).
    if args.version {
        println!("kloop {}", version_string());
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(check) = args.check_permissions {
        let (project_id, named) = match check {
            PermissionCheck::CurrentProject => {
                let cwd = std::env::current_dir().context("cannot determine cwd")?;
                let project_id = WorkspaceIdentity::resolve(&cwd)
                    .project_id()
                    .cloned()
                    .context("cannot determine the current project's identity")?;
                (project_id, false)
            }
            PermissionCheck::Project(project_id) => (project_id, true),
        };
        let store = project_store::ProjectStore::new(user_config::private_state_root()?);
        return match store.load_blocking(&project_id) {
            // 没有记录过权限文件（目录或文件不存在）不等于“有效”：显式给出的 ID 多半是抄错了，
            // 不能报成通过；当前目录的项目只是还没记过授权。
            Ok(snapshot) if snapshot.revision == 0 => {
                println!("No permission policy is recorded for project {project_id}.");
                Ok(if named {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                })
            }
            Ok(_) => {
                println!("Permission policy for project {project_id} is valid.");
                Ok(ExitCode::SUCCESS)
            }
            Err(error) => {
                println!("{}", store.load_failure_report(&project_id, &error));
                Ok(ExitCode::FAILURE)
            }
        };
    }
    let cwd = std::env::current_dir().context("cannot determine cwd")?;
    // Session storage resolves before the user config is parsed: `--list-sessions`
    // must keep working when `~/.kloop/config.toml` is broken, so the store needs
    // the private-state root but never its contents.
    let session_store = if args.mock {
        SessionStore::hermetic(&cwd)
    } else {
        SessionStore::global(user_config::private_state_root()?)
    };
    if args.list_sessions {
        list_sessions(&session_store, &cwd, args.all);
        return Ok(ExitCode::SUCCESS);
    }
    if args.all {
        anyhow::bail!("--all only applies to --list-sessions");
    }
    // Worktree mode is the single-session feature (plan 35 slice 2): --serve has
    // per-thread configs and no client cwd-switch protocol, --mock has no git.
    if args.worktree.is_some() && (args.serve || args.mock) {
        anyhow::bail!("--worktree is not supported with --serve or --mock");
    }
    let (process, mcp_lifecycle) = ProcessState::load(&args).await?;
    // One dispatch, one teardown: whichever front-end ran, the MCP transports
    // come down after it and before its result is propagated.
    let result = run_front_end(args, process, session_store, cwd).await;
    mcp_lifecycle.shutdown().await;
    result
}

/// A full-width rule, printed once when an interactive launch starts. Several
/// kloop runs in one terminal otherwise run together in the scrollback.
fn launch_rule() {
    // A terminal that reports no width (a pty with no window size set) gets
    // the conventional 80 rather than a rule of nothing.
    let width = crossterm::terminal::size()
        .map(|(columns, _)| usize::from(columns))
        .ok()
        .filter(|columns| *columns >= 8)
        .unwrap_or(80);
    println!("\x1b[2m{}\x1b[0m", "─".repeat(width.min(200)));
}

/// Pick the front-end the flags asked for and run it to completion.
async fn run_front_end(
    args: CliArgs,
    mut process: ProcessState,
    session_store: SessionStore,
    cwd: std::path::PathBuf,
) -> Result<ExitCode> {
    if args.serve {
        return run_serve(args, process, session_store).await;
    }
    // One probe for this cwd: trust, the session partition, the permission
    // layer and the scheduler key all read the same identity.
    let identity = if args.mock {
        WorkspaceIdentity::ephemeral(cwd.clone())
    } else {
        WorkspaceIdentity::resolve(&cwd)
    };
    // Workspace trust (plan 193) comes before everything a front-end does —
    // before a session file exists, before the directory is read. A declined
    // directory is not an error: the human chose to leave.
    if trust::asks_for_trust(args.serve, args.headless, args.mock, trust::stdin_is_tty()) {
        // One rule per interactive launch, so several launches in one
        // scrollback are told apart at a glance.
        launch_rule();
        if !trust::ensure_trusted(process.runtime.project_store(), &identity) {
            return Ok(ExitCode::SUCCESS);
        }
    }
    // `--plain` planned its MCP servers instead of connecting them: now that
    // the directory is trusted (or was already), start the handshakes. A
    // declined directory returned above, so no configured server ever ran.
    if args.plain {
        process.connect_deferred_mcp().await?;
    }
    let Some(session) = SessionState::open(&args, &cwd, &process, &session_store, identity)? else {
        return Ok(ExitCode::SUCCESS);
    };
    // Headless (`--headless`) takes precedence over the interactive
    // front-ends — including --mock, so `--mock --headless` is a hermetic
    // end-to-end run for CI. One turn, print the result, exit by outcome.
    if args.headless {
        return run_headless_turn(args, process, session, &cwd).await;
    }
    // The TUI is the default entry point; --plain keeps the line-based REPL,
    // and --mock's scripted demo stays on plain output where it is readable.
    if args.mock || args.plain {
        return plain::run_plain(args, process, session).await;
    }
    run_tui(args, process, session, cwd).await
}

/// Server mode's per-thread `Config` builder. Process-wide transports and policy
/// stay shared, while each thread rebuilds cwd-bound context, skills, permission
/// anchors, and its sandbox workspace root.
fn serve_config_factory(
    args: CliArgs,
    process: &ProcessState,
    session_store: SessionStore,
) -> kloop_server::ConfigFactory {
    let provider = process.provider.clone();
    let runtime = process.runtime.clone();
    let tool_sources = process.tool_sources.clone();
    Arc::new(move |options, catalog, approver, questioner, notify| {
        let identity = if args.mock {
            WorkspaceIdentity::ephemeral(options.cwd.clone())
        } else {
            WorkspaceIdentity::resolve(&options.cwd)
        };
        let workspace = prepare_workspace(
            &args,
            &options.cwd,
            &runtime,
            &session_store,
            &identity,
            &|warning| notify(warning),
        )?;
        let WorkspaceSetup {
            project,
            session_dirs,
            sandbox,
            skills,
        } = workspace;
        let mut cfg = config_from_settings(
            &args,
            &provider,
            &runtime,
            approver,
            questioner,
            notify,
            &tool_sources,
            &project,
            &identity,
            sandbox,
            skills,
            &options.cwd,
            &session_dirs,
        )?;
        let current_provider = cfg.provider_route.provider_id().to_string();
        let current_model = cfg.provider_route.model().to_string();
        // `--mock` builds a fresh scripted provider in `config_from_settings`;
        // the process catalog's mock entry has an empty script, so keep the
        // thread's own catalog instead of overwriting it.
        let catalog = if args.mock {
            Arc::clone(&cfg.provider_catalog)
        } else {
            cfg.provider_catalog = Arc::clone(&catalog);
            Arc::clone(&catalog)
        };
        if options.provider_id.is_some() || options.model.is_some() {
            let provider_id = options
                .provider_id
                .as_deref()
                .unwrap_or_else(|| provider.initial_provider());
            cfg.provider_route = catalog
                .initial_route(provider_id, options.model.as_deref())
                .map_err(anyhow::Error::new)?;
        } else {
            cfg.provider_route = catalog
                .initial_route(&current_provider, Some(&current_model))
                .map_err(anyhow::Error::new)?;
        }
        Ok(cfg)
    })
}

/// `--serve`: the multi-session JSON-RPC server on stdio.
async fn run_serve(
    args: CliArgs,
    process: ProcessState,
    session_store: SessionStore,
) -> Result<ExitCode> {
    if !args.images.is_empty() {
        eprintln!("\x1b[2m[--image ignored with --serve; send images via the RPC client]\x1b[0m");
    }
    let factory = serve_config_factory(args.clone(), &process, session_store.clone());
    let read_args = args.clone();
    let mut server = kloop_server::ServerConfig::new(
        factory,
        kloop_server::ServerPaths {
            store: session_store,
        },
    );
    server.provider_catalog = process.provider.catalog();
    server.mcp_servers = process.mcp_statuses;
    let config_provider = process.provider.clone();
    let config_runtime = process.runtime.clone();
    server.config_reader = Arc::new(move |cwd| {
        server_config_snapshot(&read_args, cwd, &config_provider, &config_runtime)
    });
    server.skills_reader = server_skills_reader(&args);
    kloop_server::serve_stdio(server).await?;
    Ok(ExitCode::SUCCESS)
}

/// `--headless`: one turn, print the result, exit by outcome.
async fn run_headless_turn(
    args: CliArgs,
    process: ProcessState,
    session: SessionState,
    cwd: &std::path::Path,
) -> Result<ExitCode> {
    let prompt = if args.mock {
        // The scripted demo needs no real prompt; the trigger is fixed.
        "run the demo".to_string()
    } else {
        let piped = read_stdin_if_piped().await?;
        headless::assemble_prompt(args.prompt.as_deref(), piped.as_deref())?
    };
    let notify: kloop_tui::NoteFn = Arc::new(|s: &str| eprint_note(s));
    let mut cfg = config_from_settings(
        &args,
        &process.provider,
        &process.runtime,
        Arc::new(headless::DenyApprover),
        None,
        notify,
        &process.tool_sources,
        &session.project,
        &session.identity,
        session.sandbox,
        session.skills,
        cwd,
        &session.session_dirs,
    )?;
    finalize_session_config(&args, &mut cfg, &session.session_route, &session.session_id)?;
    // An explicit headless runaway guardrail enables the otherwise-absent cap.
    if let Some(max_rounds) = args.max_rounds {
        cfg.set_max_rounds(Some(max_rounds));
    }
    let cfg = Arc::new(cfg);
    // `--worktree`: run this headless turn inside an isolated tree (plan 35
    // slice 2). Fail-closed — abort if it can't be created.
    if let Some(name) = &args.worktree
        && let Err(e) = kloop_core::worktree::enter(&cfg, name).await
    {
        eprintln!("worktree: {e:#}");
        return Ok(ExitCode::FAILURE);
    }
    let cancel = CancellationToken::new();
    let watcher = spawn_ctrl_c(cancel.clone());
    let mut driver = kloop_core::driver::SessionDriver::new(
        Arc::clone(&cfg),
        session.history,
        session.pending_images,
    )
    .map_err(|error| anyhow::anyhow!("cannot restore provider route state: {error}"))?;
    let result = headless::run_headless(
        &mut driver,
        session.session_id,
        prompt,
        args.json,
        Arc::new(Mutex::new(std::io::stdout())),
        cancel,
    )
    .await;
    watcher.abort();
    let shutdown = driver.shutdown(&result.ui).await;
    let missed = shutdown.missed;
    if missed > 0 {
        eprintln!("warning: {missed} background task(s) missed the shutdown deadline");
    }
    // Tear down the worktree (dirty kept on its branch, clean removed).
    if let Some(note) = shutdown.worktree {
        eprintln!("{}", note.trim());
    }
    Ok(ExitCode::from(result.code as u8))
}

/// The default front-end.
async fn run_tui(
    args: CliArgs,
    process: ProcessState,
    session: SessionState,
    cwd: std::path::PathBuf,
) -> Result<ExitCode> {
    let SessionState {
        identity,
        project,
        sandbox,
        skills,
        history,
        session_id,
        session_route,
        session_dirs,
        pending_images,
    } = session;
    let ProcessState {
        provider,
        runtime,
        tool_sources,
        mcp_statuses: _,
        oauth_notes,
        mcp_startup,
    } = process;
    let factory_session_id = session_id.clone();
    let worktree = args.worktree.clone();
    // The TUI paints first and connects MCP afterwards, so its label appears on
    // the opening frame. Warnings become notes (stderr would fight the
    // viewport); the deferred merge pass runs only once the catalogs exist.
    let startup = mcp_startup.map(|startup| {
        let server_count = startup.server_count();
        let merge_sources = tool_sources.clone();
        let defer_threshold = runtime.defer_threshold();
        let shell_programs = runtime.shell_programs().clone();
        kloop_tui::StartupTask {
            label: format!("MCP connecting {server_count} server(s)…"),
            run: Box::new(move |reporter| {
                Box::pin(async move {
                    let warn_reporter = reporter.clone();
                    let warn = move |line: &str| warn_reporter.note(line);
                    let progress_reporter = reporter.clone();
                    let progress = move |progress: mcp::McpStartupProgress<'_>| {
                        progress_reporter.line(Some(format!(
                            "MCP connecting {}/{total} · {} {}",
                            progress.done,
                            progress.name,
                            if progress.connected {
                                "ready"
                            } else {
                                "failed"
                            },
                            total = progress.total,
                        )));
                    };
                    match startup.connect(&warn, Some(&progress)).await {
                        Ok(_) => {
                            for warning in tool_merge_warnings(
                                &merge_sources,
                                defer_threshold,
                                &shell_programs,
                            ) {
                                reporter.note(&warning);
                            }
                        }
                        Err(error) => {
                            reporter.note(&format!("MCP startup failed: {error:#}"));
                        }
                    }
                    reporter.line(None);
                })
            }),
        }
    });
    // Restore the stderr fallback as soon as the TUI exits (including an early
    // setup error), so post-UI MCP shutdown warnings do not hit a closed TUI
    // event channel.
    let _oauth_notes_reset = oauth_notes.reset_on_drop();
    let tui_settings = runtime.tui_settings();
    kloop_tui::run(
        move |approver, questioner, notify| {
            // Before the MCP startup task runs its handshakes, route background
            // OAuth warnings into the transcript instead of raw stderr.
            oauth_notes.install(notify.clone());
            let mut cfg = config_from_settings(
                &args,
                &provider,
                &runtime,
                approver,
                Some(questioner),
                notify,
                &tool_sources,
                &project,
                &identity,
                sandbox.clone(),
                skills.clone(),
                &cwd,
                &session_dirs,
            )?;
            finalize_session_config(&args, &mut cfg, &session_route, &factory_session_id)?;
            Ok(cfg)
        },
        startup,
        history,
        session_id,
        pending_images,
        worktree,
        &version_string(),
        tui_settings,
    )
    .await?;
    Ok(ExitCode::SUCCESS)
}

/// How long the stdin read may take before it says so on stderr.
///
/// A redirect or a pipe that already holds the prompt returns at once. Anything
/// slower is a producer that has not written yet — legitimate, so the read goes
/// on waiting — but from outside, a run blocked here is indistinguishable from a
/// slow first sampling request. That ambiguity cost a 2h25m stall once; one line
/// ends it (lesson 182).
const STDIN_WAIT_NOTE_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether stdin is a source a prompt can actually be piped from, which is
/// narrower than "not a terminal".
///
/// `is_terminal()` answers "would reading block on a human", and using it as
/// "is there piped input" gets two of three cases right: a terminal is skipped,
/// a pipe or a redirect is read to EOF. The third is an open non-tty that never
/// reaches EOF — a socket on fd 0, which is what a parent process that keeps its
/// end open leaves behind. `read_to_string` on that never returns, and the run
/// dies before its first sampling request with nothing written and no timeout.
///
/// So the test is the file type, not the terminal-ness: a FIFO or a regular file
/// is piped input, and anything else is treated as absent. Ignoring a prompt that
/// was genuinely sent through a socket costs a clear "no prompt" refusal, which
/// is a trade the silent hang does not offer.
#[cfg(unix)]
fn stdin_is_pipeable() -> bool {
    use std::io::IsTerminal as _;
    use std::os::fd::AsFd as _;

    !std::io::stdin().is_terminal() && fd_is_pipeable(std::io::stdin().as_fd())
}

/// The file-type half of [`stdin_is_pipeable`], over any descriptor so it can be
/// tested against the real kinds rather than whatever fd 0 happens to be.
#[cfg(unix)]
fn fd_is_pipeable(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    // `st_mode`'s width differs by platform, so the classification goes through
    // rustix rather than masking the raw bits here.
    rustix::fs::fstat(fd).is_ok_and(|stat| {
        matches!(
            rustix::fs::FileType::from_raw_mode(stat.st_mode),
            rustix::fs::FileType::Fifo | rustix::fs::FileType::RegularFile
        )
    })
}

/// Windows keeps the terminal test. The hazard above is a Unix socket on fd 0;
/// nothing here has shown the equivalent, and `GetFileType` draws its line in a
/// different place, so this stays as it was until something argues otherwise.
#[cfg(not(unix))]
fn stdin_is_pipeable() -> bool {
    use std::io::IsTerminal as _;

    !std::io::stdin().is_terminal()
}

/// Read all of stdin when a prompt can be piped from it, or None when it is a
/// terminal or a source that would never end. The blocking read runs off the
/// async runtime.
async fn read_stdin_if_piped() -> Result<Option<String>> {
    use std::io::Read as _;
    if !stdin_is_pipeable() {
        return Ok(None);
    }
    let mut reader = tokio::task::spawn_blocking(|| {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf).map(|_| buf)
    });
    let joined = match tokio::time::timeout(STDIN_WAIT_NOTE_AFTER, &mut reader).await {
        Ok(joined) => joined,
        Err(_) => {
            eprintln!(
                "\x1b[2m[still reading the prompt from stdin; close it, or pass the prompt as an argument]\x1b[0m"
            );
            reader.await
        }
    };
    let text = joined
        .context("stdin reader panicked")?
        .context("cannot read stdin")?;
    Ok(Some(text))
}

/// A task that cancels `cancel` on the first Ctrl+C; the caller aborts it once
/// the turn or command finishes. The REPL's own stdin reader is idle meanwhile.
fn spawn_ctrl_c(cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel.cancel();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What counts as "a prompt could be piped from this". The terminal test
    /// alone got the socket wrong, and getting it wrong meant an unbounded read
    /// that never returns: the run died before its first sampling request with
    /// nothing written and no timeout (lesson 182). Every kind fd 0 can actually
    /// be, asserted against the real thing.
    #[cfg(unix)]
    #[test]
    fn only_a_pipe_or_a_file_counts_as_piped_stdin() {
        use std::os::fd::AsFd as _;

        let (reader, writer) = std::io::pipe().unwrap();
        assert!(fd_is_pipeable(reader.as_fd()), "a pipe is piped input");
        assert!(fd_is_pipeable(writer.as_fd()));

        let path = std::env::temp_dir().join(format!("kloop-stdin-kind-{}", std::process::id()));
        std::fs::write(&path, "prompt\n").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        assert!(fd_is_pipeable(file.as_fd()), "a redirect is piped input");
        let _ = std::fs::remove_file(&path);

        // The kind that hung: a parent that keeps its end open never sends EOF.
        let (near, far) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(!fd_is_pipeable(near.as_fd()), "a socket is not piped input");
        assert!(!fd_is_pipeable(far.as_fd()));

        let null = std::fs::File::open("/dev/null").unwrap();
        assert!(
            !fd_is_pipeable(null.as_fd()),
            "a character device is not piped input"
        );
    }

    #[test]
    fn mock_server_skills_reader_is_hermetic() {
        let root =
            std::env::temp_dir().join(format!("kloop-mock-server-skills-{}", std::process::id()));
        let skill_dir = root.join(".kloop/skills/private");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\ndescription: PRIVATE DESCRIPTION\n---\nPRIVATE BODY",
        )
        .unwrap();
        let args = parse_args(&["--mock".to_string()]).unwrap();

        let snapshot = server_skills_reader(&args)(&root).unwrap();

        assert_eq!(
            snapshot,
            SkillsSnapshot {
                cwd: root.to_string_lossy().to_string(),
                skills: Vec::new(),
                warnings: Vec::new(),
            }
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A config build that is still inside its factory must not keep the
    /// process alive after `run` returned: blocking tasks cannot be aborted,
    /// so only the runtime shutdown deadline bounds them.
    #[test]
    fn a_stuck_blocking_task_does_not_hold_runtime_shutdown() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.spawn_blocking(|| std::thread::sleep(std::time::Duration::from_secs(30)));
        let started = std::time::Instant::now();
        runtime.shutdown_timeout(std::time::Duration::from_millis(100));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
}
