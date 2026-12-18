use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::Barrier;
use tokio_util::sync::CancellationToken;

use super::*;

#[derive(Clone, Copy)]
enum Behavior {
    Echo,
    Fail,
}

struct TestBridge {
    behavior: Behavior,
    logs: Mutex<Vec<String>>,
    phases: Mutex<Vec<String>>,
    // When present, every tool call parks on the barrier before returning, so a
    // batch that is genuinely concurrent releases and a serial one deadlocks.
    barrier: Option<Arc<Barrier>>,
}

impl TestBridge {
    fn echo() -> Arc<Self> {
        Arc::new(Self {
            behavior: Behavior::Echo,
            logs: Mutex::new(Vec::new()),
            phases: Mutex::new(Vec::new()),
            barrier: None,
        })
    }
}

impl HostBridge for TestBridge {
    fn call_tool(&self, name: String, args: Value) -> BoxFuture<Result<Value, String>> {
        let behavior = self.behavior;
        let barrier = self.barrier.clone();
        Box::pin(async move {
            if let Some(b) = barrier {
                b.wait().await;
            }
            match behavior {
                Behavior::Echo => Ok(Value::String(format!("{name}({args})"))),
                Behavior::Fail => Err(format!("tool {name} refused")),
            }
        })
    }

    fn call_agent(
        &self,
        call_id: String,
        prompt: String,
        opts: Value,
    ) -> BoxFuture<Result<Value, String>> {
        Box::pin(async move { Ok(Value::String(format!("agent#{call_id}[{opts}]: {prompt}"))) })
    }

    fn log(&self, message: String) {
        self.logs.lock().unwrap().push(message);
    }

    fn phase(&self, title: String) {
        self.phases.lock().unwrap().push(title);
    }
}

const TOOLS: &[&str] = &["read_file", "bash"];

fn tool_names() -> Vec<String> {
    TOOLS.iter().map(|s| s.to_string()).collect()
}

async fn run(source: &str, bridge: Arc<dyn HostBridge>) -> Result<String> {
    run_program(
        source,
        &tool_names(),
        bridge,
        CancellationToken::new(),
        Limits::default(),
    )
    .await
}

async fn run_with_limits(
    source: &str,
    bridge: Arc<dyn HostBridge>,
    limits: Limits,
) -> Result<String> {
    run_program(
        source,
        &tool_names(),
        bridge,
        CancellationToken::new(),
        limits,
    )
    .await
}

#[tokio::test]
async fn parallel_and_pipeline_cap_item_count() {
    let limits = Limits {
        max_items_per_call: 3,
        ..Limits::default()
    };
    // At the cap: runs fine.
    let out = run_with_limits(
        "return JSON.stringify(await parallel([()=>1,()=>2,()=>3]));",
        TestBridge::echo(),
        limits,
    )
    .await
    .unwrap();
    assert_eq!(out, "[1,2,3]");
    // Over the cap: parallel throws, naming itself and the cap — never truncates.
    let err = run_with_limits(
        "return await parallel([()=>1,()=>2,()=>3,()=>4]);",
        TestBridge::echo(),
        limits,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("parallel") && err.to_string().contains("cap of 3"),
        "{err}"
    );
    // pipeline enforces the same ceiling.
    let err = run_with_limits(
        "return await pipeline([1,2,3,4], x=>x);",
        TestBridge::echo(),
        limits,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("pipeline"), "{err}");
}

#[tokio::test]
async fn tool_call_bridges_through_host_and_returns_value() {
    let out = run(
        r#"const c = await tools.read_file({ path: "a.txt" });
           return c.toUpperCase();"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(out, r#"READ_FILE({"PATH":"A.TXT"})"#);
}

#[tokio::test]
async fn tool_error_is_a_catchable_exception() {
    let bridge = Arc::new(TestBridge {
        behavior: Behavior::Fail,
        logs: Mutex::new(Vec::new()),
        phases: Mutex::new(Vec::new()),
        barrier: None,
    });
    let out = run(
        r#"try { await tools.bash({ command: "x" }); return "unreached"; }
           catch (e) { return "caught: " + e.message; }"#,
        bridge,
    )
    .await
    .unwrap();
    assert_eq!(out, "caught: tool bash refused");
}

#[tokio::test]
async fn promise_all_runs_tool_calls_concurrently() {
    // Both calls must be in flight at once to clear the 2-party barrier; a
    // serial implementation would block the first call forever (test times out).
    let bridge = Arc::new(TestBridge {
        behavior: Behavior::Echo,
        logs: Mutex::new(Vec::new()),
        phases: Mutex::new(Vec::new()),
        barrier: Some(Arc::new(Barrier::new(2))),
    });
    let fut = run(
        r#"const [a, b] = await Promise.all([
               tools.read_file({ n: 1 }),
               tools.read_file({ n: 2 }),
           ]);
           return a + "|" + b;"#,
        bridge,
    );
    let out = tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .expect("concurrent tool calls should not deadlock")
        .unwrap();
    assert_eq!(out, r#"read_file({"n":1})|read_file({"n":2})"#);
}

#[tokio::test]
async fn parallel_helper_turns_failures_into_null() {
    let bridge = Arc::new(TestBridge {
        behavior: Behavior::Fail,
        logs: Mutex::new(Vec::new()),
        phases: Mutex::new(Vec::new()),
        barrier: None,
    });
    let out = run(
        r#"const r = await parallel([
               () => tools.bash({ i: 1 }),
               () => tools.bash({ i: 2 }),
           ]);
           return JSON.stringify(r);"#,
        bridge,
    )
    .await
    .unwrap();
    assert_eq!(out, "[null,null]");
}

#[tokio::test]
async fn pipeline_flows_each_item_through_all_stages() {
    let out = run(
        r#"const r = await pipeline([1, 2, 3],
               (v) => v * 10,
               (v) => v + 1);
           return JSON.stringify(r);"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(out, "[11,21,31]");
}

#[tokio::test]
async fn pipeline_stage_failure_nulls_only_that_item() {
    let out = run(
        r#"const r = await pipeline([1, 2, 3],
               (v) => { if (v === 2) throw new Error("bad"); return v; },
               (v) => v * 100);
           return JSON.stringify(r);"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(out, "[100,null,300]");
}

#[tokio::test]
async fn pipeline_stage_receives_prev_item_and_index() {
    // item "a", index 0: stage1 → "a!", stage2 → "a" + 0 + "a!" = "a0a!"
    // item "b", index 1: stage1 → "b!", stage2 → "b" + 1 + "b!" = "b1b!"
    let out = run(
        r#"const r = await pipeline(["a", "b"],
               (prev, item, index) => prev + "!",
               (prev, item, index) => item + index + prev);
           return JSON.stringify(r);"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(out, r#"["a0a!","b1b!"]"#);
}

#[tokio::test]
async fn pipeline_has_no_barrier_between_stages() {
    // Item 1's stage 1 blocks on a gate that only item 0's stage 2 opens. A
    // per-stage barrier would deadlock (stage 2 never starts until every item
    // clears stage 1); independent per-item chains flow through.
    let fut = run(
        r#"let release;
           const gate = new Promise((r) => { release = r; });
           const out = await pipeline([0, 1],
               async (v, item, i) => { if (i === 1) await gate; return item; },
               async (v) => { if (v === 0) release(); return "done" + v; });
           return JSON.stringify(out);"#,
        TestBridge::echo(),
    );
    let out = tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .expect("pipeline must not barrier between stages (would deadlock)")
        .unwrap();
    assert_eq!(out, r#"["done0","done1"]"#);
}

#[tokio::test]
async fn agent_bridges_through_host() {
    let out = run(
        r#"return await agent("find X", { agent_type: "researcher" });"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        r#"agent#root/agent/0[{"agent_type":"researcher"}]: find X"#
    );
}

/// Top-level `agent()` calls receive stable root call identities in invocation
/// order. Concurrent helper callbacks use their explicit scope instead (covered
/// below), so completion order never assigns identity.
#[tokio::test]
async fn top_level_agent_calls_carry_stable_root_ids() {
    let out = run(
        r#"const a = await agent("one", {}); const b = await agent("two", {}); return a + "|" + b;"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        "agent#root/agent/0[{}]: one|agent#root/agent/1[{}]: two"
    );
}

#[tokio::test]
async fn helper_scopes_assign_topology_stable_agent_ids() {
    let out = run(
        r#"const p = await parallel([
               (scope) => scope.agent("left", {}),
               (scope) => scope.agent("right", {}),
           ]);
           const q = await pipeline(["a", "b"],
               (prev, item, index, scope) => scope.agent("first-" + item, {}),
               (prev, item, index, scope) => scope.agent("second-" + item, {}));
           return JSON.stringify({p, q});"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        value["p"],
        serde_json::json!([
            "agent#root/parallel/0/branch/0/agent/0[{}]: left",
            "agent#root/parallel/0/branch/1/agent/0[{}]: right"
        ])
    );
    assert_eq!(
        value["q"],
        serde_json::json!([
            "agent#root/pipeline/1/item/0/stage/1/agent/0[{}]: second-a",
            "agent#root/pipeline/1/item/1/stage/1/agent/0[{}]: second-b"
        ])
    );
}

struct CompletionBridge {
    reverse: bool,
    completed: Arc<Mutex<Vec<(String, String)>>>,
}

impl CompletionBridge {
    fn new(reverse: bool) -> Arc<Self> {
        Arc::new(Self {
            reverse,
            completed: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

impl HostBridge for CompletionBridge {
    fn call_tool(&self, _name: String, _args: Value) -> BoxFuture<Result<Value, String>> {
        Box::pin(async { Err("unused".into()) })
    }

    fn call_agent(
        &self,
        call_id: String,
        prompt: String,
        _opts: Value,
    ) -> BoxFuture<Result<Value, String>> {
        let delay_slow = self.reverse;
        let completed = self.completed.clone();
        Box::pin(async move {
            let long = if delay_slow {
                prompt == "right"
            } else {
                prompt == "left"
            };
            tokio::time::sleep(if long {
                Duration::from_millis(40)
            } else {
                Duration::from_millis(1)
            })
            .await;
            completed
                .lock()
                .unwrap()
                .push((call_id.clone(), prompt.clone()));
            Ok(Value::String(format!("{call_id}={prompt}")))
        })
    }

    fn log(&self, _message: String) {}
}

#[tokio::test]
async fn helper_call_ids_ignore_agent_completion_order() {
    let source = r#"return JSON.stringify(await parallel([
        (scope) => scope.agent("left", {}),
        (scope) => scope.agent("right", {}),
    ]));"#;
    let first = CompletionBridge::new(false);
    let first_out = run(source, first.clone()).await.unwrap();
    let second = CompletionBridge::new(true);
    let second_out = run(source, second.clone()).await.unwrap();

    assert_eq!(first_out, second_out);
    let first_completed = first.completed.lock().unwrap().clone();
    let second_completed = second.completed.lock().unwrap().clone();
    assert_eq!(first_completed[0].1, "right");
    assert_eq!(second_completed[0].1, "left");
    let mut first_by_id = first_completed;
    let mut second_by_id = second_completed;
    first_by_id.sort();
    second_by_id.sort();
    assert_eq!(first_by_id, second_by_id);
}

#[tokio::test]
async fn nested_helpers_propagate_the_parent_scope() {
    let out = run(
        r#"const out = await parallel([
               (scope) => scope.pipeline(["x", "y"],
                   (prev, item, index, child) => child.agent(item, {})),
           ]);
           return JSON.stringify(out);"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        r#"[["agent#root/parallel/0/branch/0/pipeline/0/item/0/stage/0/agent/0[{}]: x","agent#root/parallel/0/branch/0/pipeline/0/item/1/stage/0/agent/0[{}]: y"]]"#
    );
}

#[tokio::test]
async fn unscoped_agent_inside_concurrent_helper_fails_closed() {
    let out = run(
        r#"const out = await parallel([
               async () => {
                   try { await agent("unsafe", {}); return "RAN"; }
                   catch (e) { return e.message; }
               },
           ]);
           return out[0];"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    assert!(out.contains("scope.agent"), "{out}");
    assert!(out.contains("stable call identity"), "{out}");
}

#[tokio::test]
async fn root_call_while_helper_is_in_flight_fails_closed() {
    // JS cannot tell a root continuation from a callback continuation across an
    // await, so the live-callback counter deliberately rejects both. After the
    // helper settles, root calls work again.
    let out = run(
        r#"let release;
           const gate = new Promise((resolve) => { release = resolve; });
           const p = parallel([async () => { await gate; return "helper"; }]);
           let blocked;
           try { await agent("root-too-early", {}); blocked = "RAN"; }
           catch (e) { blocked = e.message; }
           release();
           const done = await p;
           const later = await agent("root-after", {});
           return JSON.stringify({ blocked, done, later });"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&out).unwrap();
    assert!(
        value["blocked"]
            .as_str()
            .is_some_and(|m| m.contains("scope.agent")),
        "{out}"
    );
    assert_eq!(value["done"], serde_json::json!(["helper"]));
    assert_eq!(value["later"], "agent#root/agent/0[{}]: root-after");
}

#[tokio::test]
async fn log_output_reaches_the_bridge() {
    let bridge = TestBridge::echo();
    run(
        r#"log("step 1"); log({ done: true }); return "ok";"#,
        bridge.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        *bridge.logs.lock().unwrap(),
        vec!["step 1", r#"{"done":true}"#]
    );
}

#[tokio::test]
async fn program_is_sandboxed_from_host_capabilities() {
    let out = run(
        r#"return JSON.stringify({
               fetch: typeof fetch,
               require: typeof require,
               process: typeof process,
               console: typeof console,
               XMLHttpRequest: typeof XMLHttpRequest,
               hostTool: typeof __call_tool,
               hostAgent: typeof __agent,
               hostLog: typeof __log,
               hostPhase: typeof __phase,
           });"#,
        TestBridge::echo(),
    )
    .await
    .unwrap();
    let caps: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(caps["fetch"], "undefined");
    assert_eq!(caps["require"], "undefined");
    assert_eq!(caps["process"], "undefined");
    assert_eq!(caps["console"], "undefined");
    assert_eq!(caps["XMLHttpRequest"], "undefined");
    assert_eq!(caps["hostTool"], "undefined");
    assert_eq!(caps["hostAgent"], "undefined");
    assert_eq!(caps["hostLog"], "undefined");
    assert_eq!(caps["hostPhase"], "undefined");
}

#[tokio::test]
async fn cancellation_ends_a_program_parked_on_a_never_settling_promise() {
    let cancel = CancellationToken::new();
    let waiter = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            cancel.cancel();
        }
    });
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        run_program(
            "await new Promise(() => {}); return 'never';",
            &tool_names(),
            TestBridge::echo(),
            cancel,
            Limits::default(),
        ),
    )
    .await;
    waiter.await.unwrap();
    let error = outcome
        .expect("cancellation did not end a suspended program")
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted"), "{error}");
}

#[tokio::test]
async fn approval_stop_ends_a_program_parked_on_a_never_settling_promise() {
    let stop = CancellationToken::new();
    let waiter = tokio::spawn({
        let stop = stop.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            stop.cancel();
        }
    });
    let outcome = tokio::time::timeout(
        Duration::from_secs(2),
        run_program_with_stop(
            "await new Promise(() => {}); return 'never';",
            &tool_names(),
            TestBridge::echo(),
            CancellationToken::new(),
            stop,
            Limits::default(),
        ),
    )
    .await;
    waiter.await.unwrap();
    let error = outcome
        .expect("approval stop did not end a suspended program")
        .unwrap_err()
        .to_string();
    assert!(error.contains("stopped"), "{error}");
}

#[derive(Default)]
struct StopGateBridge {
    started: tokio::sync::Notify,
    release: Arc<tokio::sync::Notify>,
    finished: Arc<tokio::sync::Notify>,
    script_returning: tokio::sync::Notify,
    stop: CancellationToken,
}

impl HostBridge for StopGateBridge {
    fn call_tool(&self, _name: String, _args: Value) -> BoxFuture<Result<Value, String>> {
        Box::pin(async { Err("no tools".into()) })
    }

    fn call_agent(
        &self,
        call_id: String,
        prompt: String,
        opts: Value,
    ) -> BoxFuture<Result<Value, String>> {
        if matches!(prompt.as_str(), "stop" | "retry") {
            let stop = self.stop.clone();
            return Box::pin(async move {
                stop.cancel();
                Err(format!("{prompt} refused"))
            });
        }
        self.started.notify_one();
        let release = Arc::clone(&self.release);
        let finished = Arc::clone(&self.finished);
        let stop = self.stop.clone();
        Box::pin(async move {
            release.notified().await;
            if opts["stop_on_release"] == true {
                stop.cancel();
            }
            finished.notify_one();
            Ok(Value::String(format!("agent#{call_id}[{opts}]: {prompt}")))
        })
    }

    fn log(&self, _message: String) {
        self.script_returning.notify_one();
    }
}

/// The approval stop must let an already-started host call finish, then end a
/// script suspended on a promise that will never settle.
#[tokio::test]
async fn approval_stop_waits_for_the_in_flight_host_call_then_ends_a_suspended_script() {
    let bridge = Arc::new(StopGateBridge::default());
    let mut handle = spawn_stoppable_program(
        "const value = await agent('work'); await new Promise(() => {}); return value;",
        bridge.clone(),
    );
    tokio::time::timeout(Duration::from_secs(2), bridge.started.notified())
        .await
        .expect("host call did not start");
    bridge.stop.cancel();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut handle)
            .await
            .is_err(),
        "approval stop killed an in-flight host call"
    );
    bridge.release.notify_one();
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("stopped script stayed suspended")
        .unwrap();
    let error = outcome.unwrap_err().to_string();
    assert!(error.contains("stopped"), "{error}");
    tokio::time::timeout(Duration::ZERO, bridge.finished.notified())
        .await
        .expect("the in-flight host call did not finish");
}

#[tokio::test]
async fn approval_stop_drains_an_in_flight_sibling_after_the_script_returns() {
    let bridge = Arc::new(StopGateBridge::default());
    let handle = spawn_stoppable_program(
        "agent('work'); try { await agent('stop'); } catch {} log('returning'); return 'done';",
        bridge.clone(),
    );
    tokio::time::timeout(Duration::from_secs(2), bridge.script_returning.notified())
        .await
        .expect("the script did not reach its return");
    tokio::time::timeout(Duration::ZERO, bridge.started.notified())
        .await
        .expect("the sibling did not start");
    assert!(!handle.is_finished(), "the sibling was still in flight");
    bridge.release.notify_one();
    let value = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("the run did not finish")
        .unwrap()
        .unwrap();
    assert_eq!(value, "done");
    tokio::time::timeout(Duration::ZERO, bridge.finished.notified())
        .await
        .expect("the in-flight sibling did not finish");
}

#[tokio::test]
async fn script_return_waits_for_work_that_can_still_stop_the_run() {
    for stop_on_release in [false, true] {
        let bridge = Arc::new(StopGateBridge::default());
        let source = if stop_on_release {
            "agent('work', { stop_on_release: true }); log('returning'); return 'done';"
        } else {
            "agent('work'); log('returning'); return 'done';"
        };
        let mut handle = spawn_stoppable_program(source, bridge.clone());
        tokio::time::timeout(Duration::from_secs(2), bridge.script_returning.notified())
            .await
            .expect("the script did not return");
        assert!(!bridge.stop.is_cancelled());
        tokio::select! {
            biased;
            result = &mut handle => panic!("the run returned before the host call: {result:?}"),
            _ = bridge.started.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("the host call did not start"),
        }
        bridge.release.notify_one();
        let result = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("the run did not finish")
            .unwrap();
        if stop_on_release {
            assert_eq!(
                result.unwrap_err().to_string(),
                "program stopped by the user"
            );
        } else {
            assert_eq!(result.unwrap(), "done");
        }
        tokio::time::timeout(Duration::ZERO, bridge.finished.notified())
            .await
            .expect("the in-flight call did not finish");
    }
}

#[tokio::test]
async fn approval_stop_ends_a_script_that_catches_rejected_calls_and_retries() {
    let bridge = Arc::new(StopGateBridge::default());
    let handle = spawn_stoppable_program(
        "try { await agent('stop'); } catch {} \
         for (let i = 0; i < 100; ++i) { try { await agent('retry'); } catch {} } \
         return 'kept retrying';",
        bridge,
    );
    let error = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("the run did not stop")
        .unwrap()
        .unwrap_err()
        .to_string();
    assert_eq!(error, "program stopped by the user");
}

#[tokio::test]
async fn approval_stop_bounds_js_that_keeps_computing_after_the_last_call() {
    let bridge = Arc::new(StopGateBridge::default());
    let stop = bridge.stop.clone();
    let limits = Limits {
        cpu_burst: Duration::from_millis(30),
        ..Limits::default()
    };
    let error = run_program_with_stop(
        "try { await agent('stop'); } catch {} while (true) {}",
        &tool_names(),
        bridge,
        CancellationToken::new(),
        stop,
        limits,
    )
    .await
    .unwrap_err()
    .to_string();
    assert_eq!(error, "program stopped by the user");
}

fn spawn_stoppable_program(
    source: &'static str,
    bridge: Arc<StopGateBridge>,
) -> tokio::task::JoinHandle<Result<String>> {
    tokio::spawn(async move {
        let stop = bridge.stop.clone();
        run_program_with_stop(
            source,
            &tool_names(),
            bridge,
            CancellationToken::new(),
            stop,
            Limits::default(),
        )
        .await
    })
}

/// Tool calls that return quickly used to look like one continuous synchronous
/// burst (the interrupt handler only fires while JS executes, so its tick gaps
/// stayed under the await threshold), and a program that spent most of its time
/// waiting on fast hosts was killed for "CPU time".
#[tokio::test]
async fn many_quick_host_calls_are_not_one_cpu_burst() {
    let source = "let total = 0;
        for (let i = 0; i < 40; i++) {
            let spin = 0;
            for (let j = 0; j < 150000; j++) spin += j;
            total += spin;
            total += (await tools.read_file({ path: 'x' })).length;
        }
        return String(total);";
    let out = run_program(
        source,
        &tool_names(),
        TestBridge::echo(),
        CancellationToken::new(),
        Limits {
            cpu_burst: Duration::from_millis(50),
            ..Limits::default()
        },
    )
    .await;
    assert!(out.is_ok(), "{out:?}");
}

#[test]
fn deeply_nested_scripts_are_rejected_instead_of_walked() {
    let depth = MAX_SCRIPT_DEPTH + 8;
    let script = format!(
        "export const meta = {{ name: 'deep', description: 'deep' }}; return {}1{};",
        "(".repeat(depth),
        ")".repeat(depth)
    );
    let error = prepare_workflow(&script).unwrap_err().to_string();
    assert!(error.contains("nesting"), "{error}");

    let literal_depth = MAX_META_DEPTH + 8;
    let meta = format!(
        "export const meta = {{ name: 'deep', description: 'deep', phases: {}{} }}; return 1;",
        "[".repeat(literal_depth),
        "]".repeat(literal_depth)
    );
    let error = prepare_workflow(&meta).unwrap_err().to_string();
    assert!(error.contains("meta nesting"), "{error}");

    // Ordinary nesting in the body still parses.
    let prepared =
        prepare_workflow("export const meta = { name: 'ok', description: 'ok' }; return (((1)));")
            .unwrap();
    assert!(prepared.body.contains("(((1)))"));
}

#[tokio::test]
async fn module_import_is_rejected() {
    let err = run("import x from 'fs'; return x;", TestBridge::echo())
        .await
        .unwrap_err()
        .to_string();
    assert!(!err.is_empty(), "import should fail to compile");
}

#[tokio::test]
async fn result_coercion_covers_string_object_and_nullish() {
    let obj = run(r#"return { a: 1, b: [2, 3] };"#, TestBridge::echo())
        .await
        .unwrap();
    assert_eq!(obj, r#"{"a":1,"b":[2,3]}"#);
    let nothing = run("let x = 1;", TestBridge::echo()).await.unwrap();
    assert_eq!(nothing, "");
    let raw = run(r#"return "plain string";"#, TestBridge::echo())
        .await
        .unwrap();
    assert_eq!(raw, "plain string");
}

#[tokio::test]
async fn thrown_program_error_surfaces() {
    let err = run(r#"throw new Error("boom in program");"#, TestBridge::echo())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("boom in program"), "{err}");
}

#[test]
fn workflow_meta_parser_accepts_pure_literal_and_rejects_code() {
    let prepared = prepare_workflow(
        r#"export const meta = {
            name: 'demo',
            description: 'A demo',
            phases: [{ title: 'Scan', detail: 'read inputs' }],
        };
        return args;"#,
    )
    .unwrap();
    assert_eq!(prepared.meta.name, "demo");
    assert_eq!(prepared.meta.phases[0].title, "Scan");
    assert!(prepared.body.contains("return args"));

    for bad in [
        "export const meta = buildMeta(); return 1;",
        "export const meta = { name: 'x', description: Date.now() }; return 1;",
        "return 1;",
    ] {
        assert!(prepare_workflow(bad).is_err(), "accepted bad script: {bad}");
    }
}

#[test]
fn workflow_rejects_imports_during_preparation() {
    for body in [
        "import x from 'fs';",
        "await agent('run'); await import('fs');",
    ] {
        let source = format!("export const meta = {{ name: 'x', description: 'x' }}; {body}");
        let error = prepare_workflow(&source).unwrap_err();
        assert_eq!(
            error.to_string(),
            "workflow: module imports are unavailable"
        );
    }
}

#[test]
fn workflow_meta_parser_decodes_javascript_string_escapes() {
    let prepared = prepare_workflow(
        r#"export const meta = {
            name: "\u00e9\x21\u{1F600}\uD83D\uDE00\0\n",
            description: 'line\
continued',
            phases: [{ title: "a\b\f\v\t\"\\\z", detail: "q\"q" }],
        };
        return 1;"#,
    )
    .unwrap();
    assert_eq!(prepared.meta.name, "é!😀😀\0\n");
    assert_eq!(prepared.meta.description, "linecontinued");
    assert_eq!(prepared.meta.phases[0].title, "a\u{8}\u{c}\u{b}\t\"\\z");
    assert_eq!(prepared.meta.phases[0].detail, "q\"q");
}

#[test]
fn workflow_meta_decodes_surrogate_pairs_in_both_escape_forms() {
    let prepared = prepare_workflow(
        r#"export const meta = {
            name: "\u{D83D}\u{DE00}\uD83D\
\uDE00\uD83D\u{DE00}",
            description: "😀",
        };"#,
    )
    .unwrap();
    assert_eq!(prepared.meta.name, "😀😀😀");
}

#[tokio::test]
async fn workflow_allows_locally_shadowed_clock_and_random_names() {
    let prepared = prepare_workflow(
        r#"export const meta = { name: 'shadow', description: 'shadow' };
           const Date = { now: () => 1 };
           const Math = { random: () => 2 };
           const scores = [];
           for (const performance of args.reports) {
               scores.push(performance + Date.now() + Math.random());
           }
           return scores;"#,
    )
    .unwrap();
    let result = run_workflow(
        &prepared,
        &serde_json::json!({"reports": [10, 20]}),
        TestBridge::echo(),
        CancellationToken::new(),
        Limits::default(),
    )
    .await
    .unwrap();
    assert_eq!(result, serde_json::json!([13, 23]));
}

#[tokio::test]
async fn workflow_clock_and_random_calls_fail_at_runtime() {
    for (expression, expected) in [
        ("Date.now()", "cannot read property 'now' of undefined"),
        (
            "performance.now()",
            "cannot read property 'now' of undefined",
        ),
        ("Math.random()", "not a function"),
    ] {
        let source =
            format!("export const meta = {{ name: 'x', description: 'x' }}; return {expression};");
        let prepared = prepare_workflow(&source).unwrap();
        let error = run_workflow(
            &prepared,
            &Value::Null,
            TestBridge::echo(),
            CancellationToken::new(),
            Limits::default(),
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "{expression}: {error}"
        );
    }
}

#[test]
fn workflow_meta_parser_rejects_undecodable_escapes() {
    for bad in [
        r#"export const meta = { name: "\x2", description: "x" };"#,
        r#"export const meta = { name: "\u12", description: "x" };"#,
        r#"export const meta = { name: "\uD83D", description: "x" };"#,
        r#"export const meta = { name: "\uDE00", description: "x" };"#,
        r#"export const meta = { name: "\u{110000}", description: "x" };"#,
        r#"export const meta = { name: "\u{D800}", description: "x" };"#,
        r#"export const meta = { name: "\u{DFFF}", description: "x" };"#,
        r#"export const meta = { name: "\u{}", description: "x" };"#,
        r#"export const meta = { name: "\08", description: "x" };"#,
        r#"export const meta = { name: "\7", description: "x" };"#,
    ] {
        assert!(
            prepare_workflow(bad).is_err(),
            "accepted undecodable escape: {bad}"
        );
    }
}

#[tokio::test]
async fn workflow_has_only_orchestration_globals_and_returns_json() {
    let workflow = prepare_workflow(
        r#"export const meta = {
            name: 'demo', description: 'A demo',
            phases: [{ title: 'Scan', detail: 'read inputs' }],
        };
        phase('Scan');
        const child = await agent('inspect', {});
        return {
            args,
            metaName: meta.name,
            child,
            tools: typeof tools,
            hiddenTool: typeof __call_tool,
            hiddenAgent: typeof __agent,
            hiddenLog: typeof __log,
            hiddenPhase: typeof __phase,
            process: typeof process,
            fetch: typeof fetch,
            date: typeof globalThis.Date,
            performance: typeof globalThis.performance,
            random: typeof globalThis.Math.random,
        };"#,
    )
    .unwrap();
    let bridge = TestBridge::echo();
    let out = run_workflow(
        &workflow,
        &serde_json::json!({"items": [1, 2]}),
        bridge.clone(),
        CancellationToken::new(),
        Limits::default(),
    )
    .await
    .unwrap();
    assert_eq!(out["args"], serde_json::json!({"items": [1, 2]}));
    assert_eq!(out["metaName"], "demo");
    assert_eq!(out["child"], "agent#root/agent/0[{}]: inspect");
    assert_eq!(out["tools"], "undefined");
    assert_eq!(out["hiddenTool"], "undefined");
    assert_eq!(out["hiddenAgent"], "undefined");
    assert_eq!(out["hiddenLog"], "undefined");
    assert_eq!(out["hiddenPhase"], "undefined");
    assert_eq!(out["process"], "undefined");
    assert_eq!(out["fetch"], "undefined");
    assert_eq!(out["date"], "undefined");
    assert_eq!(out["performance"], "undefined");
    assert_eq!(out["random"], "undefined");
    assert_eq!(*bridge.phases.lock().unwrap(), vec!["Scan"]);
}

#[tokio::test]
async fn runaway_cpu_loop_is_killed() {
    let err = run_program(
        "while (true) {}",
        &tool_names(),
        TestBridge::echo(),
        CancellationToken::new(),
        Limits {
            cpu_burst: Duration::from_millis(100),
            ..Limits::default()
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("CPU time limit"), "{err}");
}

#[tokio::test]
async fn cancellation_interrupts_a_loop() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = run_program(
        "while (true) {}",
        &tool_names(),
        TestBridge::echo(),
        cancel,
        Limits::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("interrupted"), "{err}");
}

#[tokio::test]
async fn memory_limit_is_enforced() {
    let err = run_program(
        "const a = []; while (true) { a.push(new Array(100000).fill(7)); }",
        &tool_names(),
        TestBridge::echo(),
        CancellationToken::new(),
        Limits {
            memory_bytes: 1024 * 1024,
            cpu_burst: Duration::from_secs(30),
            ..Limits::default()
        },
    )
    .await;
    assert!(err.is_err(), "unbounded allocation should fail");
}
