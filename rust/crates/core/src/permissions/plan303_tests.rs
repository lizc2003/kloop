// plan 303：MCP 服务器声明的 readOnlyHint 只有在该服务器被显式信任时才免问；
// 标注本身始终只作为审批卡提示，deny/ask/plan 模式仍先判定。

const TOOL: &str = "mcp__fs__read_file";

fn approval(read_only: bool, destructive: bool, open_world: bool, trusted: bool) -> SourceApproval {
    SourceApproval {
        read_only,
        destructive,
        open_world,
        trusted_readonly: trusted,
    }
}

async fn gate_with(
    mode: Mode,
    rules: PermissionRules,
    source: Option<SourceApproval>,
) -> (Result<Verdict, Refusal>, Arc<ScriptedApprover>) {
    let approver = ScriptedApprover::new(vec![Decision::Allow(ApprovalScope::Once)]);
    let permissions = gate(mode, rules, approver.clone());
    let outcome = permissions
        .gate_call_with_source(
            TOOL,
            &json!({"path": "notes.md"}),
            None,
            None,
            0,
            crate::sandbox::ExecutionContext::approval_only(false),
            None,
            source,
        )
        .await;
    (outcome.result, approver)
}

#[tokio::test]
async fn trusted_read_only_skips_the_question() {
    let (result, approver) = gate_with(
        Mode::Manual,
        rules(&[], &[], &[]),
        Some(approval(true, false, false, true)),
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(approver.ask_count(), 0);
}

#[tokio::test]
async fn untrusted_read_only_still_asks_and_shows_its_hints() {
    let (result, approver) = gate_with(
        Mode::Manual,
        rules(&[], &[], &[]),
        Some(approval(true, false, true, false)),
    )
    .await;
    assert!(result.is_ok());
    let asked = approver.asked();
    assert_eq!(asked.len(), 1);
    let notice = asked[0].notice.as_deref().unwrap();
    assert!(notice.contains("read-only"), "{notice}");
    assert!(notice.contains("open world"), "{notice}");
    assert!(
        asked[0]
            .description
            .contains("[server declares: read-only · open world]"),
        "{}",
        asked[0].description
    );
}

#[tokio::test]
async fn explicit_destructive_hint_withholds_the_relaxation() {
    let (result, approver) = gate_with(
        Mode::Manual,
        rules(&[], &[], &[]),
        Some(approval(true, true, false, true)),
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(approver.ask_count(), 1);
    let notice = approver.asked()[0].notice.clone().unwrap();
    assert!(notice.contains("destructive"), "{notice}");
}

#[tokio::test]
async fn deny_and_ask_rules_keep_their_say_over_a_trusted_hint() {
    let (denied, approver) = gate_with(
        Mode::Manual,
        rules(&[], &[TOOL], &[]),
        Some(approval(true, false, false, true)),
    )
    .await;
    assert!(matches!(denied, Err(Refusal::Denied(reason)) if reason.contains("deny")));
    assert_eq!(approver.ask_count(), 0);

    let (asked, approver) = gate_with(
        Mode::Manual,
        rules(&[], &[], &[TOOL]),
        Some(approval(true, false, false, true)),
    )
    .await;
    assert!(asked.is_ok());
    assert_eq!(approver.ask_count(), 1);
}

#[tokio::test]
async fn plan_mode_ignores_server_read_only_claims() {
    // Plan mode's admission is kloop's own verdict. Opting into a server's
    // annotation only spares the question at the later self-verdict layer.
    for trusted in [true, false] {
        let (result, approver) = gate_with(
            Mode::Plan,
            rules(&[], &[], &[]),
            Some(approval(true, false, false, trusted)),
        )
        .await;
        assert!(matches!(result, Err(Refusal::Denied(_))), "trusted={trusted}");
        assert_eq!(approver.ask_count(), 0);
    }
}