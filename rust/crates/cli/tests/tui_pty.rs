#![cfg(unix)]

mod tui_pty_support;

use std::path::Path;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Result;
use anyhow::bail;
use tokio::sync::Mutex;

use tui_pty_support::ChatFixture;
use tui_pty_support::McpFixture;
use tui_pty_support::PtyHarness;
use tui_pty_support::PtyOptions;
use tui_pty_support::contains_bytes;
use tui_pty_support::find_bytes;
use tui_pty_support::skip_nested_seatbelt_test;
use tui_pty_support::sse_text;
use tui_pty_support::sse_tool_call;

static PTY_TEST_LOCK: Mutex<()> = Mutex::const_new(());

/// How long the screen must stay untouched before a frame counts as final.
/// The predicate a test waits on is satisfied by a transitional frame — the
/// repaint behind it is still in flight — and that frame is the wrong one to
/// put in a baseline.
const QUIET: Duration = Duration::from_millis(250);

const CTRL_C: &[u8] = b"\x03";
const CURSOR_POSITION_QUERY: &[u8] = b"\x1b[6n";
const BEGIN_SYNCHRONIZED_UPDATE: &[u8] = b"\x1b[?2026h";
const END_SYNCHRONIZED_UPDATE: &[u8] = b"\x1b[?2026l";
const LEFT: &[u8] = b"\x1b[D";
const RIGHT: &[u8] = b"\x1b[C";
const BACKSPACE: &[u8] = b"\x7f";
const DELETE: &[u8] = b"\x1b[3~";
const ENTER: &[u8] = b"\r";
// Composer motion chords (plan 211), in the raw encodings a terminal sends: C0
// control bytes for the Ctrl letters, `ESC`+letter for Meta chords, and CSI
// modifier forms for the modified arrows.
const CTRL_A: &[u8] = b"\x01";
const CTRL_E: &[u8] = b"\x05";
const CTRL_B: &[u8] = b"\x02";
const CTRL_F: &[u8] = b"\x06";
const ALT_B: &[u8] = b"\x1bb";
const ALT_F: &[u8] = b"\x1bf";
const ALT_LEFT: &[u8] = b"\x1b[1;3D";
const ALT_RIGHT: &[u8] = b"\x1b[1;3C";
const CTRL_LEFT: &[u8] = b"\x1b[1;5D";
const CTRL_RIGHT: &[u8] = b"\x1b[1;5C";
const SHIFT_ENTER_CSI_U: &[u8] = b"\x1b[13;2u";
const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";
const KEYBOARD_ENHANCEMENT_PUSH: &[u8] = b"\x1b[>1u";
const KEYBOARD_ENHANCEMENT_POP: &[u8] = b"\x1b[<1u";
const ALTERNATE_SCREEN_SEQUENCES: &[&[u8]] = &[
    b"\x1b[?47h",
    b"\x1b[?47l",
    b"\x1b[?1047h",
    b"\x1b[?1047l",
    b"\x1b[?1049h",
    b"\x1b[?1049l",
];

fn spawn(fixture: &ChatFixture, rows: u16, cols: u16) -> Result<PtyHarness> {
    PtyHarness::spawn(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        rows,
        cols,
    )
}

fn wait_for_boot(harness: &mut PtyHarness) -> Result<()> {
    harness.wait_for("TUI boot", Duration::from_secs(10), |frame| {
        frame.contains(">_ kloop")
            && frame.contains("tui-pty-model")
            && frame.contains("Type a message")
            && frame.contains("[manual]")
            && frame.bracketed_paste
            && frame.cpr_count >= 1
    })?;
    Ok(())
}

fn graceful_exit(harness: &mut PtyHarness) -> Result<()> {
    harness.write(CTRL_C)?;
    harness.wait_for("first Ctrl+C arms exit", Duration::from_secs(2), |frame| {
        frame.contains("press Ctrl+C again to exit")
    })?;
    harness.write(CTRL_C)?;
    let status = harness.wait_for_exit(Duration::from_secs(3))?;
    if !status.success() {
        bail!("kloop exited with {}", status.exit_code());
    }
    Ok(())
}

/// Last occurrence of `needle`, for asking "which frame was this byte in?".
fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

fn assert_no_alternate_screen(raw: &[u8]) {
    for sequence in ALTERNATE_SCREEN_SEQUENCES {
        assert!(
            !contains_bytes(raw, sequence),
            "alternate-screen sequence appeared: {sequence:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_answers_cpr_without_alternate_screen() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("unused")]).await;
    let mut harness = spawn(&fixture, 30, 100)?;
    wait_for_boot(&mut harness)?;

    graceful_exit(&mut harness)?;
    let raw = harness.raw();
    assert!(contains_bytes(&raw, b"\x1b[6n"));
    assert!(contains_bytes(&raw, b"\x1b[?2004h"));
    assert!(contains_bytes(&raw, KEYBOARD_ENHANCEMENT_PUSH));
    assert!(contains_bytes(&raw, KEYBOARD_ENHANCEMENT_POP));
    assert_no_alternate_screen(&raw);
    assert!(!harness.emergency_killed());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_alert_respects_focus_and_includes_slash_skills() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture =
        ChatFixture::start(vec![sse_text("focused reply"), sse_text("skill reply")]).await;
    let provider_config = format!(
        "provider = \"openai-compat\"\n\n\
         [providers.openai-compat]\n\
         wire_api = \"chat\"\n\
         base_url = \"{}\"\n\
         auth_header = {{ Authorization = \"Bearer synthetic-tui-pty-key\" }}\n\
         model = \"tui-pty-model\"\n\n\
         [tui]\n\
         notification = \"osc9\"\n",
        fixture.uri(),
    );
    let mut harness = PtyHarness::spawn_with_options(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        30,
        100,
        &PtyOptions {
            provider_config: Some(&provider_config),
            files: &[(
                ".kloop/skills/pty-notify/SKILL.md",
                "---\nname: pty-notify\ndescription: Exercise skill completion.\n---\nDeliver the skill reply.\n",
            )],
            ..PtyOptions::default()
        },
    )?;
    wait_for_boot(&mut harness)?;
    let completion = b"\x1b]9;Turn completed\x07";

    harness.write(b"\x1b[Ifocused prompt\r")?;
    harness.wait_for("focused turn finished", Duration::from_secs(10), |frame| {
        frame.contains("focused reply") && frame.contains("Worked for")
    })?;
    assert!(!contains_bytes(&harness.raw(), completion));

    harness.write(b"\x1b[O/pty-notify \r")?;
    harness.wait_for("skill turn finished", Duration::from_secs(10), |frame| {
        frame.contains("skill reply") && frame.count("Worked for") >= 2
    })?;
    assert!(contains_bytes(&harness.raw(), completion));
    let mark = harness.raw_mark();

    harness.write(b"/help \r")?;
    harness.wait_for_quiescent("help output", Duration::from_secs(10), QUIET, |frame| {
        frame.contains("/help") && frame.contains("/context")
    })?;
    graceful_exit(&mut harness)?;
    assert!(!contains_bytes(&harness.raw_since(mark), completion));
    Ok(())
}

/// A goal runs its turns back to back: the row above the composer counts them,
/// and only the end of the goal reaches the desktop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_goal_shows_where_it_stands_and_alerts_once() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![
        sse_text("first half"),
        sse_text(r#"{"verdict":"not_met","reason":"second half is missing"}"#),
        sse_text("second half"),
        sse_text(r#"{"verdict":"limit_reached","reason":"two turns were allowed"}"#),
        sse_text("resumed work"),
        sse_text(r#"{"verdict":"met","reason":"both halves are there"}"#),
    ])
    .await;
    let provider_config = format!(
        "provider = \"openai-compat\"\n\n\
         [providers.openai-compat]\n\
         wire_api = \"chat\"\n\
         base_url = \"{}\"\n\
         auth_header = {{ Authorization = \"Bearer synthetic-tui-pty-key\" }}\n\
         model = \"tui-pty-model\"\n\n\
         [tui]\n\
         notification = \"osc9\"\n",
        fixture.uri(),
    );
    let mut harness = PtyHarness::spawn_with_options(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        30,
        100,
        &PtyOptions {
            provider_config: Some(&provider_config),
            ..PtyOptions::default()
        },
    )?;
    wait_for_boot(&mut harness)?;

    harness.write(b"\x1b[O/goal write both halves, or stop after 2 turns\r")?;
    harness.wait_for_quiescent("goal paused", Duration::from_secs(10), QUIET, |frame| {
        frame.contains("goal · paused after 2 turns · /goal resume continues · write both halves")
    })?;
    let raw = harness.raw();
    assert!(contains_bytes(&raw, b"\x1b]9;Goal paused\x07"));
    assert!(!contains_bytes(&raw, b"\x1b]9;Turn completed\x07"));
    let mark = harness.raw_mark();

    harness.write(b"/goal resume\r")?;
    harness.wait_for_quiescent("goal met", Duration::from_secs(10), QUIET, |frame| {
        frame.contains("goal met after 1 turn") && !frame.contains("goal · ")
    })?;
    graceful_exit(&mut harness)?;
    let raw = harness.raw_since(mark);
    assert!(contains_bytes(&raw, b"\x1b]9;Goal met\x07"));
    assert!(!contains_bytes(&raw, b"\x1b]9;Turn completed\x07"));
    assert_eq!(fixture.requests().len(), 6);
    Ok(())
}

const SESSION_ID: &str = "20260101-000000-sched";

/// A session file that opens as `SESSION_ID`: the preamble, then `more` lines,
/// whose ids go on from `#3`.
fn seed_session(
    home: &Path,
    workspace: &Path,
    provider_base: &str,
    more: &[serde_json::Value],
) -> Result<()> {
    let store = kloop_core::session_store::SessionStore::global(home.join(".kloop"));
    let dirs = store.ensure(workspace)?;
    let fingerprint = kloop_provider::Provider::endpoint_fingerprint_for(
        kloop_protocol::ProviderApiFamily::OpenAiChatCompletions,
        provider_base,
    );
    let header = serde_json::json!({
        "type": "session",
        "id": format!("{SESSION_ID}#1"),
        "format_version": 1,
        "ts": 1_700_000_000_000u64,
        "runtime": {"cwd": workspace.to_string_lossy()},
    });
    // A resumable transcript must open with its initial provider route
    // before any history; this session has no messages, just the preamble.
    let route = serde_json::json!({
        "type": "provider_route_initial",
        "id": format!("{SESSION_ID}#2"),
        "parent": format!("{SESSION_ID}#1"),
        "ts": 1_700_000_000_001u64,
        "route_revision": 1,
        "route_boundary": 2,
        "source": "initial",
        "provider_id": "openai-compat",
        "api_family": "open_ai_chat_completions",
        "endpoint_fingerprint": fingerprint,
        "model": "tui-pty-model",
        "continuity": "preserved",
    });
    let mut lines = vec![header.to_string(), route.to_string()];
    lines.extend(more.iter().map(serde_json::Value::to_string));
    std::fs::write(
        dirs.sessions.join(format!("{SESSION_ID}.jsonl")),
        lines.join("\n") + "\n",
    )?;
    Ok(())
}

/// Reopening a session shows its goal and starts nothing; the turn the user
/// then asks for ends like any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopened_goal_waits_for_the_user() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![
        sse_text("only talking"),
        sse_text("second half"),
        sse_text(r#"{"verdict":"met","reason":"both halves are there"}"#),
    ])
    .await;
    let base = fixture.uri();
    let provider_config = format!(
        "provider = \"openai-compat\"\n\n\
         [providers.openai-compat]\n\
         wire_api = \"chat\"\n\
         base_url = \"{base}\"\n\
         auth_header = {{ Authorization = \"Bearer synthetic-tui-pty-key\" }}\n\
         model = \"tui-pty-model\"\n\n\
         [tui]\n\
         notification = \"osc9\"\n",
    );
    let goal = serde_json::json!({
        "type": "goal",
        "id": format!("{SESSION_ID}#3"),
        "parent": format!("{SESSION_ID}#2"),
        "ts": 1_700_000_000_002u64,
        "goal": {
            "objective": "write both halves",
            "check": null,
            "max_turns": null,
            "paused": null,
            "turns": 2,
            "last": "second half is missing",
            "judged": true,
        },
    });
    let prepare = |home: &Path, workspace: &Path| {
        seed_session(home, workspace, &base, std::slice::from_ref(&goal))
    };
    let spawn = |args: &[&str]| {
        PtyHarness::spawn_with_options(
            Path::new(env!("CARGO_BIN_EXE_kloop")),
            &base,
            30,
            100,
            &PtyOptions {
                args,
                provider_config: Some(&provider_config),
                prepare: Some(&prepare),
                ..PtyOptions::default()
            },
        )
    };
    let note = "this session has a goal, paused after 2 turns";

    let mut plain = spawn(&["--plain", "--resume", SESSION_ID])?;
    plain.wait_for("plain goal note", Duration::from_secs(10), |frame| {
        frame.contains(note)
    })?;
    plain.write(b"exit\r")?;
    assert!(plain.wait_for_exit(Duration::from_secs(5))?.success());

    let mut tui = spawn(&["--resume", SESSION_ID])?;
    wait_for_boot(&mut tui)?;
    let row = "goal · paused after 2 turns · /goal resume continues · write both halves";
    tui.wait_for_quiescent("paused goal", Duration::from_secs(10), QUIET, |frame| {
        frame.contains(note) && frame.contains(row)
    })?;
    assert!(fixture.requests().is_empty());

    tui.write(b"\x1b[Ohow is it going?\r")?;
    tui.wait_for_quiescent("ordinary turn", Duration::from_secs(10), QUIET, |frame| {
        frame.contains("only talking") && frame.contains("Worked for") && frame.contains(row)
    })?;
    assert_eq!(fixture.requests().len(), 1);
    assert!(contains_bytes(&tui.raw(), b"\x1b]9;Turn completed\x07"));

    tui.write(b"/goal resume\r")?;
    tui.wait_for_quiescent("goal met", Duration::from_secs(10), QUIET, |frame| {
        frame.contains("goal met after 1 turn") && !frame.contains("goal · ")
    })?;
    graceful_exit(&mut tui)?;
    assert_eq!(fixture.requests().len(), 3);
    Ok(())
}

/// The TUI paints before the MCP handshake and shows the pending server in its
/// footer; input during that window must not start a turn, so the first turn
/// still sees the full catalog.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_paints_mcp_progress_and_gates_input_until_connected() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("after-startup")]).await;
    // initialize and tools/list each wait: long enough to type into the gated
    // window, short enough to keep the suite quick.
    let mcp = McpFixture::start(Duration::from_millis(800)).await;
    let provider_config = format!(
        "provider = \"openai-compat\"\n\n\
         [providers.openai-compat]\n\
         wire_api = \"chat\"\n\
         base_url = \"{}\"\n\
         auth_header = {{ Authorization = \"Bearer synthetic-tui-pty-key\" }}\n\
         model = \"tui-pty-model\"\n\n\
         [mcp.servers.slow]\n\
         url = \"{}\"\n\
         bearer_token = \"synthetic-mcp-token\"\n",
        fixture.uri(),
        mcp.uri(),
    );
    let mut harness = PtyHarness::spawn_with_options(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        30,
        100,
        &PtyOptions {
            provider_config: Some(&provider_config),
            ..PtyOptions::default()
        },
    )?;

    harness.wait_for("MCP startup line", Duration::from_secs(10), |frame| {
        frame.contains("MCP connecting 1 server(s)")
    })?;
    assert!(
        fixture.requests().is_empty(),
        "the provider was called before the MCP catalog settled"
    );

    // Typing and submitting during the handshake must be dropped: the composer
    // stays empty and no turn reaches the provider.
    harness.write(b"too early")?;
    harness.write(ENTER)?;
    harness.wait_for_quiescent(
        "startup finished",
        Duration::from_secs(15),
        QUIET,
        |frame| !frame.contains("MCP connecting"),
    )?;

    harness.write(b"after ready")?;
    harness.write(ENTER)?;
    harness.wait_for("reply after startup", Duration::from_secs(15), |frame| {
        frame.contains("after-startup")
    })?;
    let requests = fixture.requests();
    assert_eq!(
        requests.len(),
        1,
        "only the post-startup turn may reach the provider: {requests:?}"
    );
    // The turn carries injected reminders, so match the input rather than the
    // whole block; a leaked pre-startup submit would show up here too.
    assert!(
        requests[0]
            .user_texts
            .iter()
            .any(|text| text.contains("after ready")),
        "post-startup input missing: {:?}",
        requests[0].user_texts
    );
    assert!(
        !requests[0]
            .user_texts
            .iter()
            .any(|text| text.contains("too early")),
        "input submitted during startup leaked into a turn: {:?}",
        requests[0].user_texts
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

/// A durable scheduled task that comes due while a resumed session is still
/// connecting MCP must not start a turn: the wake waits for the gate. Once the
/// gate opens, the delivery request already carries the server's tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restored_scheduled_wake_waits_for_the_mcp_startup() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("timer delivered")]).await;
    let mcp = McpFixture::start_gated_with_tools(&[("echo", "echo back")]).await;
    let provider_config = format!(
        "provider = \"openai-compat\"\n\n\
         [providers.openai-compat]\n\
         wire_api = \"chat\"\n\
         base_url = \"{}\"\n\
         auth_header = {{ Authorization = \"Bearer synthetic-tui-pty-key\" }}\n\
         model = \"tui-pty-model\"\n\n\
         [mcp.servers.slow]\n\
         url = \"{}\"\n\
         bearer_token = \"synthetic-mcp-token\"\n",
        fixture.uri(),
        mcp.uri(),
    );
    // A resumed session needs a transcript and a due durable job before kloop
    // starts: the scheduler binds while the MCP handshakes are still running.
    let provider_base = fixture.uri();
    let prepare = move |home: &Path, workspace: &Path| -> Result<()> {
        seed_session(home, workspace, &provider_base, &[])?;
        let project_key =
            kloop_core::project::WorkspaceIdentity::resolve(workspace).scheduler_key();
        let scheduler_dir = home.join(".kloop").join("scheduler").join(&project_key);
        std::fs::create_dir_all(&scheduler_dir)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
        let job_id = kloop_core::resource_id::fresh("job-")?;
        let job = serde_json::json!({
            "version": 1,
            "project_key": project_key,
            "jobs": [{
                "id": job_id,
                "owner": SESSION_ID,
                "cron": "* * * * *",
                "prompt": "timer work",
                "created_at_ms": now - 120_000,
                "next_fire_at_ms": now - 5_000,
                "recurring": false,
                "durable": true,
                "kind": "cron",
                "generation": 1
            }]
        });
        std::fs::write(
            scheduler_dir.join("scheduled_tasks.json"),
            serde_json::to_vec_pretty(&job)?,
        )?;
        Ok(())
    };
    let mut harness = PtyHarness::spawn_with_options(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        30,
        100,
        &PtyOptions {
            args: &["--resume", SESSION_ID],
            provider_config: Some(&provider_config),
            prepare: Some(&prepare),
            ..PtyOptions::default()
        },
    )?;

    harness.wait_for("MCP startup line", Duration::from_secs(10), |frame| {
        frame.contains("MCP connecting 1 server(s)")
    })?;
    mcp.wait_for_handshake().await?;
    // 观察期间 tools/list 一直由屏障阻塞；即使测试恢复较晚，也不会把握手
    // 完成后的合法唤醒误判成提前请求。一次性任务避免等待跨分钟时重复投递。
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        fixture.requests().is_empty(),
        "the scheduled wake ran before MCP settled: {:?}",
        fixture.requests()
    );
    mcp.release_handshake();

    harness.wait_for("timer reply", Duration::from_secs(20), |frame| {
        frame.contains("timer delivered") && frame.contains("Worked for")
    })?;
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0]
            .user_texts
            .iter()
            .any(|text| text.contains("timer work")),
        "the scheduled prompt never reached the model: {:?}",
        requests[0].user_texts
    );
    assert!(
        requests[0]
            .tool_names
            .iter()
            .any(|name| name == "slow__echo"),
        "the first request lacks the MCP tool: {:?}",
        requests[0].tool_names
    );

    graceful_exit(&mut harness)?;
    assert!(contains_bytes(
        &harness.raw(),
        b"\x1b]7501;state=done:app=kloop\x1b\\"
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resize_keeps_the_current_viewport_in_sync() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("unused")]).await;
    let mut harness = spawn(&fixture, 30, 100)?;
    wait_for_boot(&mut harness)?;

    let input = "r".repeat(70);
    harness.write(input.as_bytes())?;
    harness.wait_for(
        "wide composer layout",
        Duration::from_millis(1500),
        |frame| frame.cols == 100 && frame.cursor.1 == 72,
    )?;

    harness.resize(16, 60)?;
    harness.wait_for("shrink redraw", Duration::from_millis(1500), |frame| {
        frame.rows == 16 && frame.cols == 60 && frame.cursor.1 == 14 && frame.contains("[manual]")
    })?;
    // PTY 读到局部重绘不代表整屏已经完成，计数、光标与快照必须检查同一个稳定帧。
    let shrunk = harness.wait_for_quiescent(
        "shrunk screen settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.rows == 16 && frame.cols == 60,
    )?;
    assert_eq!(harness.pty_size()?, (16, 60));
    assert!(shrunk.cursor.0 < shrunk.rows && shrunk.cursor.1 < shrunk.cols);
    assert_eq!(shrunk.count("[manual]"), 1);
    insta::assert_snapshot!("resize_shrunk_16x60", shrunk.stable_text());

    harness.resize(24, 100)?;
    harness.wait_for("grow redraw", Duration::from_millis(1500), |frame| {
        frame.rows == 24 && frame.cols == 100 && frame.cursor.1 == 72 && frame.contains("[manual]")
    })?;
    let grown = harness.wait_for_quiescent(
        "grown screen settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.rows == 24 && frame.cols == 100,
    )?;
    assert_eq!(harness.pty_size()?, (24, 100));
    assert!(grown.cursor.0 < grown.rows && grown.cursor.1 < grown.cols);
    assert_eq!(grown.count("[manual]"), 1);
    insta::assert_snapshot!("resize_grown_24x100", grown.stable_text());

    graceful_exit(&mut harness)?;
    Ok(())
}

/// A front-end that stops answering CPR after boot must not take kloop down
/// on resize: the viewport answers from the last position it sent, so no
/// second query is sent and the redraw does not wait out crossterm's 2s
/// timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resize_redraws_when_cpr_goes_unanswered_after_boot() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("unused")]).await;
    let mut harness = PtyHarness::spawn_with_options(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        30,
        100,
        &PtyOptions {
            answer_only_boot_cpr: true,
            ..PtyOptions::default()
        },
    )?;
    wait_for_boot(&mut harness)?;
    let boot_cpr = harness.snapshot().cpr_count;
    assert!(boot_cpr >= 1, "the viewport's construction probe must run");

    harness.resize(16, 60)?;
    harness.wait_for(
        "shrink redraw without a CPR reply",
        Duration::from_millis(1500),
        |frame| frame.rows == 16 && frame.cols == 60 && frame.contains("[manual]"),
    )?;
    let shrunk = harness.wait_for_quiescent(
        "shrunk screen settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.rows == 16 && frame.cols == 60,
    )?;
    assert_eq!(harness.pty_size()?, (16, 60));
    assert!(shrunk.cursor.0 < shrunk.rows && shrunk.cursor.1 < shrunk.cols);
    assert_eq!(shrunk.count("[manual]"), 1);

    harness.resize(24, 100)?;
    harness.wait_for(
        "grow redraw without a CPR reply",
        Duration::from_millis(1500),
        |frame| frame.rows == 24 && frame.cols == 100 && frame.contains("[manual]"),
    )?;
    let grown = harness.wait_for_quiescent(
        "grown screen settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.rows == 24 && frame.cols == 100,
    )?;
    assert_eq!(harness.pty_size()?, (24, 100));
    assert!(grown.cursor.0 < grown.rows && grown.cursor.1 < grown.cols);
    assert_eq!(grown.count("[manual]"), 1);
    assert_eq!(
        harness.snapshot().cpr_count,
        boot_cpr,
        "a resize must answer from the last sent position, not send another CPR"
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

/// A viewport is created at the boot height; growing past it leaves a shorter
/// viewport at the bottom of the screen, with a cursor row that no longer
/// exists after shrinking back. The cached position must be clamped to the new
/// size, or ratatui's inline resize puts the viewport below the screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shrink_after_growing_and_committing_keeps_the_ui_on_screen() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let mut long = (0..40)
        .map(|index| format!("SHRINK-OVERFLOW-{index:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    long.push_str("\n\nSHRINK_OVERFLOW_TAIL");
    let fixture = ChatFixture::start(vec![sse_text(&long)]).await;
    let mut harness = spawn(&fixture, 30, 80)?;
    wait_for_boot(&mut harness)?;

    harness.resize(60, 80)?;
    harness.wait_for("grow redraw", Duration::from_millis(1500), |frame| {
        frame.rows == 60 && frame.cols == 80 && frame.contains("[manual]")
    })?;

    harness.write(b"long turn")?;
    harness.write(ENTER)?;
    harness.wait_for("long turn ends", Duration::from_secs(8), |frame| {
        frame.contains("SHRINK_OVERFLOW_TAIL")
            && !frame.contains("Working")
            && frame.contains("Type a message")
    })?;
    // The viewport is the boot height (30), so committing this answer moves it
    // to the bottom of the 60-row screen and leaves the cursor near row 59.
    let grown = harness.wait_for_quiescent(
        "grown turn settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.rows == 60 && frame.contains("SHRINK_OVERFLOW_TAIL"),
    )?;
    assert_eq!(grown.count("[manual]"), 1);

    harness.resize(30, 80)?;
    harness.wait_for("shrink redraw", Duration::from_millis(1500), |frame| {
        frame.rows == 30
            && frame.cols == 80
            && frame.contains("[manual]")
            && frame.contains("Type a message")
    })?;
    let shrunk = harness.wait_for_quiescent(
        "shrunk screen settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.rows == 30 && frame.cols == 80,
    )?;
    assert_eq!(harness.pty_size()?, (30, 80));
    assert!(shrunk.cursor.0 < shrunk.rows && shrunk.cursor.1 < shrunk.cols);
    assert_eq!(shrunk.count("[manual]"), 1);
    assert_eq!(shrunk.count("Type a message"), 1);

    graceful_exit(&mut harness)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_turn_overflow_commits_without_scroll_regions_then_repaints() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let mut first = (0..36)
        .map(|index| format!("FIRST-OVERFLOW-{index:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    first.push_str("\n\nFIRST_OVERFLOW_TAIL");
    let fixture = ChatFixture::start(vec![sse_text(&first), sse_text("SECOND_TAIL")]).await;
    let mut harness = spawn(&fixture, 14, 80)?;
    wait_for_boot(&mut harness)?;
    let mark = harness.raw_mark();

    harness.write(b"first turn")?;
    harness.write(ENTER)?;
    // Wait for the composer, not just for the answer. The turn's last output and
    // the repainted composer land in different frames, so a predicate that stops
    // at the text returns a transitional frame — one where "Working" has gone,
    // the prompt has not yet come back, and typing into it would go nowhere.
    // Waiting for the prompt costs nothing: if it never returns, this still
    // fails, just by timeout.
    harness.wait_for("first long turn", Duration::from_secs(8), |frame| {
        frame.contains("FIRST_OVERFLOW_TAIL")
            && !frame.contains("Working")
            && frame.contains("Type a message")
    })?;

    harness.write(b"second turn")?;
    harness.write(ENTER)?;
    harness.wait_for("second turn", Duration::from_secs(8), |frame| {
        frame.contains("SECOND_TAIL")
            && !frame.contains("Working")
            && frame.contains("Type a message")
    })?;
    // 输入提示与状态行可能落在不同读取片段里，完整性断言与整屏快照都必须等重绘稳定。
    let settled = harness.wait_for_quiescent(
        "second turn settles",
        Duration::from_secs(3),
        QUIET,
        |frame| frame.contains("SECOND_TAIL") && frame.contains("Type a message"),
    )?;
    assert_eq!(settled.count("Type a message"), 1);
    assert_eq!(settled.count("[manual]"), 1);
    insta::assert_snapshot!("two_turn_overflow_14x80", settled.stable_text());

    let raw = harness.raw_since(mark);
    // Bug #1 (plan 99): a full-height inline commit must NOT drive DECSTBM scroll
    // regions — that per-row path smears committed lines in iTerm2. Overflow now
    // scrolls into scrollback with plain line feeds (append_lines) instead, so
    // none of the scroll-region control sequences may appear.
    assert!(
        find_bytes(&raw, b"\x1b[1;1r", 0).is_none(),
        "commit must not set a one-row scroll region"
    );
    assert!(
        find_bytes(&raw, b"\x1b[1S", 0).is_none(),
        "commit must not emit a scroll-region scroll-up"
    );
    // The overflow still commits, clears the inline viewport, then repaints the
    // first turn's tail followed by the second turn's — in that order.
    let clear = find_bytes(&raw, b"\x1b[J", 0).expect("inline clear");
    let repaint =
        find_bytes(&raw, b"FIRST_OVERFLOW_TAIL", clear).expect("first tail repaint after clear");
    let second = find_bytes(&raw, b"SECOND_TAIL", repaint).expect("second tail after first");
    assert!(
        clear < repaint && repaint < second,
        "commit ordering in raw output"
    );
    // Plan 103 (the black flash): that clear blanks the whole inline viewport,
    // so it must not reach the terminal on its own. Clear and repaint ride one
    // synchronized-update frame, and nothing in the commit may stop to ask the
    // terminal where the cursor is — that `ESC[6n` blocks on crossterm's reader
    // lock (held for up to one 200ms input poll) with the screen already blank.
    assert!(
        !contains_bytes(&raw, CURSOR_POSITION_QUERY),
        "a commit must not stall on a cursor-position query"
    );
    let frame_start =
        rfind_bytes(&raw[..clear], BEGIN_SYNCHRONIZED_UPDATE).expect("clear inside a frame");
    let frame_end =
        find_bytes(&raw, END_SYNCHRONIZED_UPDATE, clear).expect("frame end after the clear");
    assert!(
        rfind_bytes(&raw[..clear], END_SYNCHRONIZED_UPDATE).is_none_or(|end| end < frame_start),
        "the clear must sit inside an open synchronized frame, not between two"
    );
    assert!(
        repaint < frame_end,
        "the repaint must land in the same synchronized frame as the clear"
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

/// Scrollback followed by the screen, one string per row, oldest first.
fn scrollback_and_screen(parser: &mut vt100::Parser, cols: u16) -> Vec<String> {
    parser.screen_mut().set_scrollback(usize::MAX);
    let total = parser.screen().scrollback();
    let mut rows = Vec::new();
    // Scrolled back by `offset`, the top screen row is that far from the end
    // of scrollback.
    for offset in (1..=total).rev() {
        parser.screen_mut().set_scrollback(offset);
        rows.push(parser.screen().rows(0, cols).next().unwrap_or_default());
    }
    parser.screen_mut().set_scrollback(0);
    rows.extend(parser.screen().rows(0, cols));
    rows
}

/// Plan 215: in every frame the terminal is handed, each line of the answer is
/// either on screen or in scrollback — replayed frame by frame from the raw
/// output. A frame drawn before the commit that follows it is clipped at the
/// top; handed over on its own, the answer's first lines were in neither place
/// until the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_frame_keeps_each_line_on_screen_or_in_scrollback() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let mut answer = (0..30)
        .map(|index| format!("LINE-{index:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    answer.push_str("\n\nEVERY_FRAME_TAIL");
    let fixture = ChatFixture::start(vec![sse_text(&answer)]).await;
    let (rows, cols) = (14, 80);
    let mut harness = spawn(&fixture, rows, cols)?;
    wait_for_boot(&mut harness)?;
    let mark = harness.raw_mark();
    one_turn(&mut harness, "go", "EVERY_FRAME_TAIL")?;

    let raw = harness.raw();
    let mut parser = vt100::Parser::new(rows, cols, 10_000);
    let mut at = 0;
    let mut frames = 0;
    while let Some(end) = find_bytes(&raw, END_SYNCHRONIZED_UPDATE, at) {
        let end = end + END_SYNCHRONIZED_UPDATE.len();
        parser.process(&raw[at..end]);
        at = end;
        if end <= mark {
            continue;
        }
        let seen: Vec<String> = scrollback_and_screen(&mut parser, cols)
            .iter()
            .filter_map(|row| row.find("LINE-").map(|i| row[i..i + 7].to_string()))
            .collect();
        let expected: Vec<String> = (0..seen.len())
            .map(|index| format!("LINE-{index:02}"))
            .collect();
        assert_eq!(seen, expected, "the frame ending at byte {end}");
        frames += 1;
    }
    assert!(frames > 0, "the turn was drawn");
    assert_eq!(
        scrollback_and_screen(&mut parser, cols)
            .iter()
            .filter(|row| row.contains("LINE-"))
            .count(),
        30
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn double_ctrl_c_restores_terminal_modes_without_emergency_kill() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("unused")]).await;
    let mut harness = spawn(&fixture, 24, 90)?;
    wait_for_boot(&mut harness)?;
    let mark = harness.raw_mark();

    harness.write(CTRL_C)?;
    harness.wait_for("exit arm", Duration::from_secs(2), |frame| {
        frame.contains("press Ctrl+C again to exit")
    })?;
    harness.write(CTRL_C)?;
    let status = harness.wait_for_exit(Duration::from_secs(3))?;
    assert!(status.success());
    assert!(!harness.emergency_killed());

    let raw = harness.raw();
    assert_no_alternate_screen(&raw);
    let restore = &raw[mark.min(raw.len())..];
    let keyboard_pop =
        find_bytes(restore, KEYBOARD_ENHANCEMENT_POP, 0).expect("keyboard enhancement pop");
    let paste_disable =
        find_bytes(restore, b"\x1b[?2004l", keyboard_pop).expect("bracketed paste disable");
    assert!(keyboard_pop < paste_disable);
    assert!(contains_bytes(restore, b"\x1b[?25h"));
    assert!(restore.ends_with(b"\r\n"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bracketed_crlf_paste_submits_a_logical_multiline_message() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("PASTE_ACK")]).await;
    let mut harness = spawn(&fixture, 24, 100)?;
    wait_for_boot(&mut harness)?;

    harness.write(BRACKETED_PASTE_START)?;
    harness.write(b"abc\r\ndef")?;
    harness.write(BRACKETED_PASTE_END)?;
    harness.write(ENTER)?;
    harness.wait_for(
        "pasted multiline response",
        Duration::from_secs(8),
        |frame| frame.contains("PASTE_ACK") && !frame.contains("Working"),
    )?;

    let requests = fixture.requests();
    let request = requests.last().expect("one OpenAI request");
    assert_eq!(
        request.user_texts.last().map(String::as_str),
        Some("abc\ndef")
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn csi_u_shift_enter_submits_a_multiline_message() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("MULTILINE_ACK")]).await;
    let mut harness = spawn(&fixture, 24, 100)?;
    wait_for_boot(&mut harness)?;

    harness.write(b"first")?;
    harness.write(SHIFT_ENTER_CSI_U)?;
    harness.write(b"second")?;
    harness.write(ENTER)?;
    harness.wait_for("multiline response", Duration::from_secs(8), |frame| {
        frame.contains("MULTILINE_ACK") && !frame.contains("Working")
    })?;

    let requests = fixture.requests();
    let request = requests.last().expect("one OpenAI request");
    assert_eq!(request.model, "tui-pty-model");
    assert_eq!(
        request.user_texts.last().map(String::as_str),
        Some("first\nsecond")
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unicode_input_round_trips_through_real_binary_editing() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("UNICODE_ACK")]).await;
    let mut harness = spawn(&fixture, 24, 100)?;
    wait_for_boot(&mut harness)?;

    let expected = "Ae\u{301}B界C👩🏽‍💻D";
    harness.write(expected.as_bytes())?;

    // Forward-delete the complete ZWJ cluster, then restore it in place.
    harness.write(LEFT)?;
    harness.write(LEFT)?;
    harness.write(DELETE)?;
    harness.write("👩🏽‍💻".as_bytes())?;

    // Backspace the complete CJK grapheme, then restore it in place.
    harness.write(LEFT)?;
    harness.write(LEFT)?;
    harness.write(BACKSPACE)?;
    harness.write("界".as_bytes())?;

    // Backspace must remove the base plus combining mark as one grapheme.
    harness.write(LEFT)?;
    harness.write(LEFT)?;
    harness.write(BACKSPACE)?;
    harness.write("e\u{301}".as_bytes())?;

    // Traverse B, CJK, C, ZWJ, and D back to the document end.
    for _ in 0..5 {
        harness.write(RIGHT)?;
    }
    harness.write(ENTER)?;
    harness.wait_for("Unicode response", Duration::from_secs(8), |frame| {
        frame.contains("UNICODE_ACK") && !frame.contains("Working")
    })?;

    let requests = fixture.requests();
    let request = requests.last().expect("one OpenAI request");
    assert_eq!(request.model, "tui-pty-model");
    assert_eq!(
        request.user_texts.last().map(String::as_str),
        Some(expected)
    );

    graceful_exit(&mut harness)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn question_answer_scrolls_edits_and_submits_the_complete_text() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let question = "What should change?";
    let fixture = ChatFixture::start(vec![
        sse_tool_call(
            "question-edit",
            "ask_user_question",
            &serde_json::json!({
                "questions": [{
                    "header": "Edit answer",
                    "question": question,
                    "options": [
                        {"label": "A", "description": "first"},
                        {"label": "B", "description": "second"}
                    ],
                    "multi_select": false
                }]
            }),
        ),
        sse_text("QUESTION_EDIT_ACK"),
    ])
    .await;
    let mut harness = spawn(&fixture, 24, 80)?;
    wait_for_boot(&mut harness)?;
    harness.write(b"ask me")?;
    harness.write(ENTER)?;
    harness.wait_for("question options", Duration::from_secs(8), |frame| {
        frame.contains("Type something else")
    })?;
    harness.write(b"3")?;
    harness.wait_for("answer editor", Duration::from_secs(3), |frame| {
        frame.contains("Your answer >")
    })?;
    let middle = "中文e\u{301} ".repeat(91);
    let pasted = format!("HEAD{middle}尾巴👩🏽‍💻Z");
    harness.write(BRACKETED_PASTE_START)?;
    harness.write(pasted.as_bytes())?;
    harness.write(BRACKETED_PASTE_END)?;
    harness.wait_for_quiescent("long answer tail", Duration::from_secs(4), QUIET, |frame| {
        frame.contains("尾巴") && frame.contains("Z")
    })?;
    // vt100 按码点推进 emoji 的列宽；字形输出核对原始字节，编辑结果核对完整工具回答。
    assert!(contains_bytes(&harness.raw(), "👩🏽‍💻".as_bytes()));
    harness.write(LEFT)?;
    harness.write(BACKSPACE)?;
    harness.write(LEFT)?;
    harness.write(DELETE)?;
    harness.write("改".as_bytes())?;
    let frame = harness.wait_for_quiescent(
        "edit tail in place",
        Duration::from_secs(4),
        QUIET,
        |frame| frame.contains("尾改Z"),
    )?;
    let tail_row = frame
        .text
        .lines()
        .position(|line| line.contains("尾改Z"))
        .unwrap();
    assert_eq!(usize::from(frame.cursor.0), tail_row);
    assert!(frame.cursor.1 < frame.cols);

    harness.resize(16, 40)?;
    harness.wait_for_quiescent(
        "narrow answer tail",
        Duration::from_secs(4),
        QUIET,
        |frame| frame.cols == 40 && frame.contains("尾改Z"),
    )?;
    harness.write(CTRL_A)?;
    harness.write(b"X")?;
    harness.wait_for_quiescent("answer start", Duration::from_secs(4), QUIET, |frame| {
        frame.contains("Your answer > XHEAD")
    })?;
    harness.write(CTRL_E)?;
    harness.write(ALT_B)?;
    harness.write(ALT_F)?;
    harness.write(SHIFT_ENTER_CSI_U)?;
    harness.write(b"END")?;
    harness.write(ENTER)?;
    harness.wait_for(
        "question answer received",
        Duration::from_secs(8),
        |frame| frame.contains("QUESTION_EDIT_ACK") && !frame.contains("Working"),
    )?;
    let expected = format!("XHEAD{middle}尾改Z\nEND");
    let quoted = serde_json::to_string(&expected)?;
    let expected_result = format!(
        "The user answered: \"{question}\"={quoted}. Read the answers carefully — they may request clarification, changes, or that you not proceed — and follow what they actually say."
    );
    assert_eq!(
        fixture.requests().last().unwrap().tool_texts,
        vec![expected_result]
    );
    graceful_exit(&mut harness)?;
    Ok(())
}

/// Press Enter and assert the fake provider received exactly `expected` as the
/// user text, so the assertion is about what editing produced, not the screen.
fn submit_and_expect(
    harness: &mut PtyHarness,
    fixture: &ChatFixture,
    ack: &str,
    expected: &str,
) -> Result<()> {
    harness.write(ENTER)?;
    harness.wait_for("edited turn", Duration::from_secs(8), |frame| {
        frame.contains(ack) && !frame.contains("Working")
    })?;
    let requests = fixture.requests();
    let request = requests.last().expect("one OpenAI request");
    assert_eq!(request.model, "tui-pty-model");
    assert_eq!(
        request.user_texts.last().map(String::as_str),
        Some(expected)
    );
    Ok(())
}

/// Word motion driven by the raw Meta encodings: `ESC`+`b`/`f` (what macOS
/// Terminal sends for Option+letter) and the CSI modifier forms for
/// Option/Control+arrow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn meta_word_motion_round_trips_through_real_terminal_bytes() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("META_ACK")]).await;
    let mut harness = spawn(&fixture, 24, 100)?;
    wait_for_boot(&mut harness)?;

    harness.write(b"one two three")?;
    harness.write(ALT_B)?; // start of "three"
    harness.write(ALT_B)?; // start of "two"
    harness.write(ALT_F)?; // end of "two"
    harness.write(ALT_RIGHT)?; // end of "three"
    harness.write(CTRL_LEFT)?; // start of "three"
    harness.write(CTRL_RIGHT)?; // end of "three"
    harness.write(ALT_LEFT)?; // start of "three"
    harness.write(ALT_LEFT)?; // start of "two"
    harness.write(b"X")?; // "one Xtwo three"

    submit_and_expect(&mut harness, &fixture, "META_ACK", "one Xtwo three")?;
    graceful_exit(&mut harness)?;
    Ok(())
}

/// Ctrl+A/E (hard line ends) and Ctrl+B/F (one grapheme), sent as their C0
/// control bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_base_motion_keys_round_trip_through_real_terminal_bytes() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("CTRL_ACK")]).await;
    let mut harness = spawn(&fixture, 24, 100)?;
    wait_for_boot(&mut harness)?;

    harness.write(b"ab cd")?;
    harness.write(CTRL_A)?; // line start
    harness.write(CTRL_F)?; // one grapheme -> after "a"
    harness.write(CTRL_F)?; // -> after "ab"
    harness.write(CTRL_B)?; // back one grapheme
    harness.write(b"Z")?; // "aZb cd"
    harness.write(CTRL_E)?; // line end
    harness.write(b"!")?; // "aZb cd!"

    submit_and_expect(&mut harness, &fixture, "CTRL_ACK", "aZb cd!")?;
    graceful_exit(&mut harness)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Whole-screen layout baselines (plan 149).
//
// The tests above assert terminal-protocol facts: no alternate screen, no
// scroll region, a CPR that gets answered. These assert the other half — what
// the screen actually looks like once a turn has landed. They drive the real
// binary the same way, but every one of them ends on one `insta` baseline of
// the settled frame, so a regression in wrapping, indentation, alignment or
// spacing has somewhere to show up. `cargo insta review` accepts a new one.
// ---------------------------------------------------------------------------

fn spawn_with_files(
    fixture: &ChatFixture,
    rows: u16,
    cols: u16,
    files: &[(&str, &str)],
) -> Result<PtyHarness> {
    PtyHarness::spawn_with_options(
        Path::new(env!("CARGO_BIN_EXE_kloop")),
        &fixture.uri(),
        rows,
        cols,
        &PtyOptions {
            files,
            ..PtyOptions::default()
        },
    )
}

/// Send one message and return the screen once it has stopped moving.
fn one_turn(harness: &mut PtyHarness, message: &str, tail: &str) -> Result<String> {
    harness.write(message.as_bytes())?;
    harness.write(ENTER)?;
    harness.wait_for("turn completes", Duration::from_secs(8), |frame| {
        frame.contains(tail) && !frame.contains("Working") && frame.contains("Type a message")
    })?;
    let settled =
        harness.wait_for_quiescent("screen settles", Duration::from_secs(3), QUIET, |frame| {
            frame.contains(tail) && frame.contains("Type a message")
        })?;
    Ok(settled.stable_text())
}

/// Markdown structure: an ordered list, a nested bullet under one of its items,
/// a fenced code block, and prose around them. The `markdown` unit tests check
/// the lines this produces; only the whole screen shows how those lines sit
/// against each other once wrapped to 80 columns and drawn under the banner.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn markdown_reply_with_a_list_and_a_code_block_fills_the_screen() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let reply = concat!(
        "Two things to change, then a check:\n\n",
        "1. Move the guard above the early return.\n",
        "2. Keep the counter monotonic:\n",
        "   - never reset it on reconnect\n",
        "   - let it wrap at `u32::MAX`\n\n",
        "```rust\n",
        "fn bump(counter: &mut u32) {\n",
        "    *counter = counter.wrapping_add(1);\n",
        "}\n",
        "```\n\n",
        "That is MARKDOWN_TAIL.",
    );
    let fixture = ChatFixture::start(vec![sse_text(reply)]).await;
    let mut harness = spawn(&fixture, 24, 80)?;
    wait_for_boot(&mut harness)?;

    let screen = one_turn(&mut harness, "what should I change?", "MARKDOWN_TAIL")?;
    insta::assert_snapshot!("markdown_list_and_code_24x80", screen);

    graceful_exit(&mut harness)?;
    Ok(())
}

/// One tool call and its result. `read_file` is read-only, so the gate lets it
/// through without a prompt and the turn runs end to end: a tool row, its
/// preview, then the model's closing text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tool_call_and_its_result_fill_the_screen() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![
        sse_tool_call(
            "call-read-1",
            "read_file",
            &serde_json::json!({"path": "notes.txt"}),
        ),
        sse_text("The file says TOOLROW_TAIL."),
    ])
    .await;
    let mut harness = spawn_with_files(&fixture, 24, 80, &[("notes.txt", "alpha\nbeta\ngamma\n")])?;
    wait_for_boot(&mut harness)?;

    let screen = one_turn(&mut harness, "read notes.txt", "TOOLROW_TAIL")?;
    insta::assert_snapshot!("tool_call_and_result_24x80", screen);

    graceful_exit(&mut harness)?;
    Ok(())
}

/// A shell call, whose command gets a row of its own under the header (plan
/// 160). The summary and the command are each long enough that the old
/// one-row header would have truncated the command away entirely; `seq` is on
/// the read-only argv list, so the gate lets the turn run without a prompt.
/// 这条命令在真实的 seatbelt 里跑；嵌套在 kloop 沙箱内时会被拒、停在升级询问上，所以跳过。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shell_command_gets_a_row_of_its_own() -> Result<()> {
    if skip_nested_seatbelt_test() {
        return Ok(());
    }
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![
        sse_tool_call(
            "call-bash-1",
            "bash",
            &serde_json::json!({
                "command": "seq 1 3 && echo alpha && echo beta && echo gamma",
                "description": "Check that the counter and the three echoes agree",
            }),
        ),
        sse_text("They agree. BASHROW_TAIL."),
    ])
    .await;
    let mut harness = spawn(&fixture, 24, 80)?;
    wait_for_boot(&mut harness)?;

    let screen = one_turn(&mut harness, "count to three", "BASHROW_TAIL")?;
    insta::assert_snapshot!("bash_command_row_24x80", screen);

    graceful_exit(&mut harness)?;
    Ok(())
}

/// The route picker's last stage, whole screen. Which levels it lists is unit
/// tested; what seven rows of label-plus-detail actually look like stacked above
/// the composer — and that `unset` and `none` read as the different things they
/// are — only shows here. `tui-pty-model` declares no `efforts`, so this is the
/// undeclared case: all six levels plus `unset`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_effort_picker_fills_the_screen() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let fixture = ChatFixture::start(vec![sse_text("unused")]).await;
    let mut harness = spawn(&fixture, 24, 80)?;
    wait_for_boot(&mut harness)?;

    // `/` opens the completion menu, which eats the first Enter; Tab completes
    // the entry and closes it, and the summary line leaving the screen is how
    // this test knows the next Enter will submit.
    harness.write(b"/effort")?;
    harness.wait_for("slash menu filtered", Duration::from_secs(3), |frame| {
        frame.contains(SUMMARY)
    })?;
    harness.write(b"\t")?;
    harness.wait_for("slash menu closed", Duration::from_secs(3), |frame| {
        !frame.contains(SUMMARY)
    })?;
    harness.write(ENTER)?;

    let settled =
        harness.wait_for_quiescent("picker settles", Duration::from_secs(5), QUIET, |frame| {
            frame.contains("How much reasoning?")
        })?;
    insta::assert_snapshot!("effort_picker_24x80", settled.stable_text());

    graceful_exit(&mut harness)?;
    Ok(())
}

/// The `/effort` row's summary in the slash menu, used above as "the menu is
/// open" and then as "the menu is gone".
const SUMMARY: &str = "show or set the session reasoning effort";

/// A result longer than the preview cap. The transcript must show the first few
/// lines and say how much it dropped, rather than letting a long file push the
/// composer off the bottom — the "…more" hint is exactly the kind of detail a
/// `contains()` check never looks at.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_tool_result_is_truncated_on_screen() -> Result<()> {
    let _guard = PTY_TEST_LOCK.lock().await;
    let long_file = (1..=20)
        .map(|line| format!("line {line:02} of the long file"))
        .collect::<Vec<_>>()
        .join("\n");
    let fixture = ChatFixture::start(vec![
        sse_tool_call(
            "call-read-2",
            "read_file",
            &serde_json::json!({"path": "long.txt"}),
        ),
        sse_text("Read it: TRUNCATED_TAIL."),
    ])
    .await;
    let mut harness = spawn_with_files(&fixture, 24, 80, &[("long.txt", &long_file)])?;
    wait_for_boot(&mut harness)?;

    let screen = one_turn(&mut harness, "read long.txt", "TRUNCATED_TAIL")?;
    insta::assert_snapshot!("long_tool_result_truncated_24x80", screen);

    graceful_exit(&mut harness)?;
    Ok(())
}
