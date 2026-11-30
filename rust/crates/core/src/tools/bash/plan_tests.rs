fn plan308_context(root: &Path) -> (crate::tools::ToolCtx, Arc<AtomicUsize>) {
    use crate::permissions::{ApprovalScope, Decision, Mode, PermissionRules, Permissions};

    let asked = Arc::new(AtomicUsize::new(0));
    let approver = Arc::new(CountingApprover {
        decision: Decision::Allow(ApprovalScope::Once),
        asked: asked.clone(),
    });
    let mut cfg = TestConfig::new("plan308").dirs(root).build().test_clone();
    cfg.cwd = root.to_path_buf();
    cfg.permissions = Arc::new(
        Permissions::new(
            Mode::Manual,
            &PermissionRules {
                allow: vec![
                    "sandbox_escalate(touch *)".into(),
                    "sandbox_network(nc)".into(),
                ],
                deny: vec!["bash(go version)".into()],
                ask: vec!["bash(go env GOPATH)".into()],
            },
            root.to_path_buf(),
            Some(approver),
        )
        .unwrap(),
    );
    cfg.sandbox = Some(Arc::new(
        SandboxPolicy::workspace(root, &[], true)
            .with_denied_read_path(&root.join("private-state")),
    ));
    assert!(cfg.permissions.enter_plan());
    (test_ctx_with_cfg(0, Arc::new(cfg)), asked)
}

#[tokio::test]
async fn plan308_real_seatbelt_dispatches_read_queries_and_blocks_side_effects() {
    if crate::sandbox::skip_nested_seatbelt_test() {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("/usr/bin/git")
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(root.join("source"), "fixture needle\n").unwrap();
    std::fs::write(root.join("private-state"), "PLAN308-PRIVATE").unwrap();
    std::fs::write(root.join(".env"), "PLAN308-SECRET").unwrap();
    git(&["add", "--", "source"]);
    let (ctx, asked) = plan308_context(&root);
    assert!(ctx.cfg.permissions.sandbox_escalation_remembered("touch work-marker"));
    let child_cfg = ctx.cfg.subagent_from(
        &ctx.cfg.effective_workspace(), None, "agent-1".parse().unwrap(),
    );
    let child = test_ctx_with_cfg(1, Arc::new(child_cfg));
    assert_eq!(child.cfg.permissions.mode(), crate::permissions::Mode::Plan);
    for ctx in [&ctx, &child] {
        let (out, error) = run_tool("bash", bash_input("git grep needle"), ctx).await;
        assert!(!error && out.contains("source:fixture needle"), "{out}");
        assert!(!out.contains("[exit status"), "{out}");
    }
    for (command, expected) in [
        ("ls 2>/dev/null", Some("source")),
        ("git status >/dev/null", None),
        ("cat source >|/dev/null", None),
        ("cat >|/dev/null", None),
    ] {
        let (out, error) = run_tool("bash", bash_input(command), &ctx).await;
        assert!(!error && !out.contains("[exit status"), "{command}: {out}");
        if let Some(expected) = expected {
            assert!(out.contains(expected), "{command}: {out}");
        }
    }
    let expected_user = std::process::Command::new("/usr/bin/whoami")
        .output()
        .unwrap();
    assert!(expected_user.status.success(), "{expected_user:?}");
    let expected_user = String::from_utf8(expected_user.stdout).unwrap();
    for command in ["/usr/bin/whoami", "/usr/bin/id -un"] {
        let (out, error) = run_tool("bash", bash_input(command), &ctx).await;
        assert!(!error, "{command}: {out}");
        assert_eq!(out.trim(), expected_user.trim(), "{command}");
    }
    let (out, error) = run_tool("bash", bash_input("/usr/bin/id"), &ctx).await;
    assert!(!error && out.contains(expected_user.trim()), "{out}");
    assert!(!out.contains("[exit status"), "{out}");

    match std::process::Command::new("go").args(["env", "GOROOT"]).output() {
        Ok(expected) => {
            assert!(expected.status.success(), "{expected:?}");
            let (out, error) = run_tool("bash", bash_input("go env GOROOT"), &ctx).await;
            assert!(!error, "{out}");
            assert_eq!(out.trim(), String::from_utf8(expected.stdout).unwrap().trim());
            let (files, error) = run_tool("glob", json!({
                "pattern": "src/net/http/client.go", "path": out.trim(),
            }), &ctx).await;
            assert!(!error && files.ends_with("/src/net/http/client.go"), "{files}");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("go is unavailable; skipping the GOROOT query");
        }
        Err(error) => panic!("cannot run go: {error}"),
    }

    for (input, reason) in [
        (bash_input("cat > verify.go <<'EOF'\npackage main\nEOF\ngo run verify.go"), "plan mode"),
        (bash_input("echo x >& verify.go"), "plan mode"),
        (bash_input("echo x >& -"), "plan mode"),
        (bash_input("echo x >& \"-\""), "plan mode"),
        (bash_input("rm -rf source"), "plan mode"),
        (bash_input("go env GOPATH"), "plan mode"),
        (bash_input("if git grep needle; then"), "plan mode"),
        (json!({"command": "git grep needle", "background": true}), "plan mode"),
        (bash_input("go version"), "deny permission rule"),
        (bash_input("cat .env"), "sensitive path"),
    ] {
        let (out, error) = run_tool("bash", input, &ctx).await;
        assert!(error && out.contains(reason), "{out}");
    }

    let scratch = tempfile::tempdir().unwrap();
    let temp_marker = scratch.path().join("temp-marker");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let domain = crate::resource_id::fresh("org.kloop.plan308.").unwrap();
    let hint = "Plan mode ran this command in a read-only sandbox";
    // Denials the classifier can name (writes, reads, network) carry the hint.
    let hinted = [
        ("touch work-marker".to_string(), &ctx),
        (format!("touch '{}'", temp_marker.display()), &ctx),
        ("/bin/sh -c 'touch child-marker'".into(), &child),
        (format!("/usr/bin/nc -z -w 1 127.0.0.1 {port}"), &ctx),
        ("cat private-state".into(), &ctx),
    ];
    for (command, ctx) in hinted {
        let (out, error) = run_tool("bash", bash_input(&command), ctx).await;
        assert!(!error, "{command}: {out}");
        assert!(out.contains(hint), "{command}: {out}");
        assert!(!out.contains("Re-ran") && !out.contains("PLAN308-PRIVATE"), "{command}: {out}");
    }
    // A Plan-only refusal needs its own classifier; until then only the outcome
    // (non-zero, nothing written) is asserted here.
    let command = format!("/usr/bin/defaults write {domain} KloopFixture -bool YES");
    let (out, error) = run_tool("bash", bash_input(&command), &ctx).await;
    assert!(!error && out.contains("[exit status"), "{out}");
    assert!(!out.contains("Re-ran") && !out.contains("PLAN308-PRIVATE"), "{out}");
    // An ordinary non-zero exit is the command's result, not a sandbox refusal.
    let (out, error) = run_tool("bash", bash_input("git grep nobody-matches-this"), &ctx).await;
    assert!(!error && out.contains("[exit status 1]"), "{out}");
    assert!(!out.contains(hint), "{out}");
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    for marker in [
        root.join("verify.go"),
        root.join("-"),
        root.join("work-marker"),
        root.join("child-marker"),
        temp_marker,
    ] {
        assert!(!marker.exists(), "{}", marker.display());
    }
    assert_eq!(std::fs::read_to_string(root.join("source")).unwrap(), "fixture needle\n");
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    let prefs = std::process::Command::new("/usr/bin/defaults")
        .args(["read", &domain, "KloopFixture"])
        .output().unwrap();
    if prefs.status.success() {
        let _ = std::process::Command::new("/usr/bin/defaults")
            .args(["delete", &domain, "KloopFixture"]).output();
    }
    assert!(!prefs.status.success(), "{prefs:?}");

    let (out, error) = run_tool("exit_plan_mode", json!({"plan": "Create the work marker."}), &ctx).await;
    assert!(!error, "{out}");
    assert_eq!(ctx.cfg.permissions.mode(), crate::permissions::Mode::Manual);
    let (out, error) = run_tool("bash", bash_input("touch work-marker"), &ctx).await;
    assert!(!error && root.join("work-marker").is_file(), "{out}");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn plan308_nested_seatbelt_refuses_configured_sandbox_without_asking() {
    if crate::sandbox::skip_nested_seatbelt_test() {
        return;
    }
    const NESTED: &str = "KLOOP_PLAN308_NESTED_FIXTURE";
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    if std::env::var_os(NESTED).is_some() {
        // The probe must see the outer sandbox and refuse to nest.
        assert!(!crate::sandbox::seatbelt_applicable());
        std::fs::write(root.join("source"), "fixture needle\n").unwrap();
        let (ctx, asked) = plan308_context(&root);
        // When a workspace sandbox is configured but cannot be applied, Plan
        // Bash fails closed instead of running uncontained.
        for command in ["ls", "git status", "go env GOROOT"] {
            let (out, error) = run_tool("bash", bash_input(command), &ctx).await;
            assert!(
                error && out.contains("cannot run in a read-only sandbox"),
                "{command}: {out}"
            );
            assert!(!out.contains("sandbox_apply"), "{command}: {out}");
        }
        // Only an explicitly unsandboxed workspace uses the static classifier.
        let mut unsandboxed_cfg = ctx.cfg.test_clone();
        unsandboxed_cfg.sandbox = None;
        let unsandboxed = test_ctx_with_cfg(0, Arc::new(unsandboxed_cfg));
        let (out, error) = run_tool("bash", bash_input("ls 2>/dev/null"), &unsandboxed).await;
        assert!(!error && out.contains("source"), "{out}");
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        return;
    }
    let output = std::process::Command::new(crate::sandbox::SEATBELT_EXE)
        .args(["-p", "(version 1)(allow default)(deny network*)", "--"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tools::bash::tests::seatbelt::plan308_nested_seatbelt_refuses_configured_sandbox_without_asking",
            "--nocapture",
        ])
        .env(NESTED, "1")
        .output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "{output:?}");
}
