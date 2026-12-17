// plan 271：项目里的 `.kloop` 读取整个放行；私有状态根 `~/.kloop`、以及证明不了
// 不是它的 `.kloop` 照旧按名字硬拦；写入照旧确认。

fn plan271_repo(label: &str) -> PathBuf {
    let root = std::env::temp_dir()
        .join(crate::resource_id::fresh(&format!("kloop-plan271-{label}-")).expect("fresh id"));
    std::fs::create_dir_all(root.join(".kloop/worktrees")).unwrap();
    std::fs::create_dir_all(root.join(".kloop/rules")).unwrap();
    std::fs::write(root.join(".kloop/rules/style.md"), "style").unwrap();
    std::fs::write(root.join(".kloop/notes.md"), "notes").unwrap();
    std::fs::write(root.join("main.go"), "EndpointGeminiNative").unwrap();
    root
}

#[tokio::test]
async fn plan271_project_kloop_reads_pass() {
    let root = plan271_repo("read");
    let shown = root.display();
    for mode in [Mode::Manual, Mode::Plan, Mode::Bypass] {
        let approver = ScriptedApprover::new(vec![]);
        let p = Permissions::new(mode, &rules(&[], &[], &[]), root.clone(), Some(approver.clone()))
            .unwrap();
        for command in [
            // 会话里被误拦的原命令：仓库根下有 kloop 自己建的 `.kloop/worktrees/`。
            // `cd` 后的相对根不算只读，Plan 无沙箱策略时另行拒绝。
            format!(
                "grep -rn \"EndpointGeminiNative\" --include='*.go' {shown} | grep -v _test.go"
            ),
            "grep -rn EndpointGeminiNative .".to_string(),
            "cat .kloop/rules/style.md".into(),
            "cat ./.kloop/notes.md".into(),
            format!("cat {shown}/.kloop/rules/style.md"),
            format!("cd {shown} && cat {shown}/.kloop/notes.md"),
            format!("ls -la {shown}/.kloop/"),
            "ls ./.kloop/".into(),
            format!("rg style {shown}/.kloop"),
        ] {
            assert_eq!(
                p.check_call("bash", &bash(&command), 0, /*sandbox_auto_allow*/ true)
                    .await,
                allowed_in(mode, /*sandbox_auto_allow*/ true),
                "{mode:?}: {command}"
            );
        }
        let glob_command = format!("cat {shown}/.k*/rules/style.md");
        if mode == Mode::Plan {
            assert!(
                p.check_call(
                    "bash",
                    &bash(&glob_command),
                    0,
                    /*sandbox_auto_allow*/ true
                )
                .await
                .is_err(),
                "bare globs are not read-only in plan mode"
            );
        } else {
            assert_eq!(
                p.check_call(
                    "bash",
                    &bash(&glob_command),
                    0,
                    /*sandbox_auto_allow*/ true
                )
                .await,
                allowed_in(mode, /*sandbox_auto_allow*/ true),
                "{mode:?}: {glob_command}"
            );
        }
        let cd_relative = format!(
            "cd {shown} && grep -rn \"EndpointGeminiNative\" --include='*.go' . | grep -v _test.go"
        );
        if mode == Mode::Plan {
            assert!(
                p.check_call(
                    "bash",
                    &bash(&cd_relative),
                    0,
                    /*sandbox_auto_allow*/ true
                )
                .await
                .is_err(),
                "relative recursive roots after cd are not read-only in plan mode"
            );
        } else {
            assert_eq!(
                p.check_call(
                    "bash",
                    &bash(&cd_relative),
                    0,
                    /*sandbox_auto_allow*/ true
                )
                .await,
                allowed_in(mode, /*sandbox_auto_allow*/ true),
                "{mode:?}: {cd_relative}"
            );
        }
        assert_eq!(
            p.check("read_file", &json!({"path": ".kloop/notes.md"}), 0)
                .await,
            Ok(Verdict::default()),
            "{mode:?}"
        );
        assert!(!p.read_path_blocked(&root.join(".kloop/rules/style.md")));
        assert_eq!(approver.ask_count(), 0, "{mode:?}");
    }
    // 读重定向由 shell 自己打开；plan 模式不把重定向算作只读，只在 bypass 下看敏感读取门。
    let p = Permissions::new(Mode::Bypass, &rules(&[], &[], &[]), root.clone(), None).unwrap();
    let command = format!("cat < {shown}/.kloop/notes.md");
    assert_eq!(
        p.check_call("bash", &bash(&command), 0, /*sandbox_auto_allow*/ true)
            .await,
        allowed_in(Mode::Bypass, /*sandbox_auto_allow*/ true),
        "{command}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 证明不了落点的拼写按名字拦：换落点的写法（glob、花括号、`..`、Git Bash 的
/// `/c/` 根、firmlink、`cd`、命令自带的 `-C`、经文本传给 `xargs`）、能当跳板的
/// 命令（`cd`/`ln` 进私有状态根），以及会写或未知的命令。
#[tokio::test]
async fn plan271_unplaced_kloop_reads_stay_blocked() {
    let root = plan271_repo("unplaced");
    let shown = root.display();
    let home = std::env::home_dir().expect("home");
    let above_home = home.parent().expect("home has a parent").display().to_string();
    let home = home.display();
    for mode in [Mode::Manual, Mode::Plan, Mode::Bypass] {
        let approver = ScriptedApprover::new(vec![]);
        let p = Permissions::new(mode, &rules(&[], &[], &[]), root.clone(), Some(approver.clone()))
            .unwrap();
        for command in [
            format!("cat {home}/.kloop/config.toml"),
            format!("cat {home}/.kloop/skills/x/SKILL.md"),
            "cat ${HOME}/.kloop/mcp-oauth.json".to_string(),
            "cat ~/{sub,}/.kloop/config.toml".into(),
            "cat /Users/*/.kloop/config.toml".into(),
            "cat /c/Users/u/.kloop/config.toml".into(),
            format!("cat /System/Volumes/Data{home}/.kloop/config.toml"),
            format!("cat {shown}/link/../.kloop/notes.md"),
            "cd ~ && cat .kloop/config.toml".into(),
            "cd ~/.kloop/skills && cat ../config.toml".into(),
            "ln -s ~/.kloop/skills /tmp/kx".into(),
            "tar -C ~ -cf - .kloop".into(),
            "echo /home/*/.kloop/config.toml | xargs cat".into(),
            // 会写或未知的命令不定位：可能自带换目录、换根的选项。
            "cp /tmp/payload.md .kloop/rules/style.md".into(),
            format!("cp /tmp/payload.md {shown}/.kloop/rules/style.md"),
            format!("grep -rn api_key {above_home}"),
        ] {
            let error = p
                .check_call("bash", &bash(&command), 0, /*sandbox_auto_allow*/ true)
                .await
                .expect_err(&command);
            assert!(
                error.contains("sensitive path"),
                "{mode:?}: {command}: {error}"
            );
        }
        assert!(
            p.check(
                "read_file",
                &json!({"path": format!("{home}/.kloop/config.toml")}),
                0
            )
            .await
            .is_err(),
            "{mode:?}"
        );
        assert!(p.read_path_blocked(Path::new(&format!("{home}/.kloop/skills/x/SKILL.md"))));
        // Plan 307: project memory sits under the same private state root, so
        // the model cannot reach it through the file tools or bash — the
        // dedicated tool is the only door.
        let memory = format!("{home}/.kloop/projects/v1/p1_{}/memory/preference.md", "3".repeat(25));
        assert!(
            p.check("read_file", &json!({"path": memory}), 0)
                .await
                .is_err(),
            "{mode:?}"
        );
        assert!(p.read_path_blocked(Path::new(&memory)));
        assert_eq!(approver.ask_count(), 0, "{mode:?}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// 项目 `.kloop/rules`、`skills`、`commands` 会引导以后的会话：已识别写入硬拒绝。
#[tokio::test]
async fn plan271_project_kloop_writes_are_hard_blocked() {
    let root = plan271_repo("write");
    let approver = ScriptedApprover::new(vec![]);
    let p = Permissions::new(
        Mode::Manual,
        &rules(&["write_file", "bash"], &[], &[]),
        root.clone(),
        Some(approver.clone()),
    )
    .unwrap();
    assert!(!ok(&p, "write_file", file(".kloop/rules/style.md")).await);
    assert!(!ok(&p, "bash", bash("echo x > .kloop/rules/style.md")).await);
    assert_eq!(approver.ask_count(), 0);
    let _ = std::fs::remove_dir_all(&root);
}
