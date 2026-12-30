//! Wire contract of servers without a handshake (spec 2026-07-28), next to the
//! handshake servers that must not notice the difference. The HTTP server here
//! checks every mirrored header against the body, as real ones do.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use kloop_mcp::McpCatalogOutdated;
use kloop_mcp::McpClient;
use kloop_mcp::McpRpcError;
use kloop_mcp::McpToolCallError;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::io::DuplexStream;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::Request;
use wiremock::Respond;
use wiremock::ResponseTemplate;
use wiremock::matchers::any;

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo":
            {"name": "kloop", "version": env!("CARGO_PKG_VERSION")},
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

fn discovered() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": ["2026-07-28"],
        "capabilities": {"tools": {"listChanged": true}, "resources": {}},
        "instructions": "  search\u{202E} first  ",
    })
}

fn text(content: &str) -> Value {
    json!({"resultType": "complete", "content": [{"type": "text", "text": content}]})
}

fn rejected(code: i64) -> Value {
    json!({"error": {"code": code, "message": "rejected"}})
}

fn answer(result: Value) -> Value {
    json!({"result": result})
}

// ---------------------------------------------------------------------------
// stdio
// ---------------------------------------------------------------------------

/// Answers each request with `reply(request)` (a `result` or `error` member;
/// `None` stays silent) and returns everything it read once the client is gone.
fn stdio_server(
    reply: impl Fn(&Value) -> Option<Value> + Send + 'static,
) -> (McpClient, tokio::task::JoinHandle<Vec<Value>>) {
    let (client_io, server_io): (DuplexStream, DuplexStream) = tokio::io::duplex(1 << 16);
    let (reader, writer) = tokio::io::split(client_io);
    let client = McpClient::over(reader, writer, None);
    let server = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server_io);
        let mut lines = BufReader::new(reader).lines();
        let mut seen = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            if let Some(mut message) = request.get("id").and_then(|_| reply(&request)) {
                message["jsonrpc"] = json!("2.0");
                message["id"] = request["id"].clone();
                let _ = writer.write_all(format!("{message}\n").as_bytes()).await;
            }
            seen.push(request);
        }
        seen
    });
    (client, server)
}

async fn finish(client: McpClient, server: tokio::task::JoinHandle<Vec<Value>>) -> Vec<Value> {
    drop(client);
    server.await.unwrap()
}

fn methods(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .map(|message| message["method"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn stdio_server_without_a_handshake_connects_lists_and_calls() {
    let (client, server) = stdio_server(|request| {
        Some(match request["method"].as_str().unwrap() {
            "server/discover" => answer(discovered()),
            "tools/list" => answer(json!({
                "resultType": "complete",
                // Annotations are an HTTP matter; an invalid one is ignored.
                "tools": [{"name": "echo", "inputSchema": {
                    "properties": {"n": {"type": "number", "x-mcp-header": "N"}},
                }}],
            })),
            "tools/call" => answer(text("hi")),
            _ => rejected(-32601),
        })
    });
    let capabilities = client.initialize().await.unwrap();
    assert!(capabilities.resources);
    assert_eq!(capabilities.instructions.as_deref(), Some("search first"));
    assert!(
        client.subscribe_tool_catalog().is_none(),
        "kloop does not subscribe, so no change can arrive"
    );
    let tools = client.list_tools().await.unwrap();
    assert_eq!((tools.len(), &tools[0].invalid), (1, &None));
    assert_eq!(
        client.call_tool("echo", &json!({"n": 1})).await.unwrap(),
        "hi"
    );

    let seen = finish(client, server).await;
    assert_eq!(
        seen[1..],
        [
            json!({"jsonrpc": "2.0", "id": 2, "method": "server/discover",
                   "params": {"_meta": meta()}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list",
                   "params": {"_meta": meta()}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                   "params": {"name": "echo", "arguments": {"n": 1}, "_meta": meta()}}),
        ]
    );
}

/// The exact bytes-on-the-wire order from before handshake-free support. A
/// server that offers both answers `initialize` and gets the same treatment.
#[tokio::test]
async fn stdio_handshake_server_sees_the_same_sequence_as_before() {
    let (client, server) = stdio_server(|request| {
        Some(match request["method"].as_str().unwrap() {
            "initialize" => answer(json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "serverInfo": {"name": "both", "version": "0"},
            })),
            "server/discover" => answer(discovered()),
            "tools/list" => answer(json!({"tools": [{"name": "echo"}]})),
            // The old revision gives this field no meaning.
            "tools/call" => answer(json!({"resultType": "other", "content": []})),
            _ => rejected(-32601),
        })
    });
    client.initialize().await.unwrap();
    client.list_tools().await.unwrap();
    client.call_tool("echo", &json!({})).await.unwrap();
    assert!(client.subscribe_tool_catalog().is_some());
    assert_eq!(
        finish(client, server).await,
        [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "kloop", "version": env!("CARGO_PKG_VERSION")},
            }}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": "echo", "arguments": {}}}),
        ]
    );
}

#[tokio::test]
async fn both_openings_failing_reports_the_handshake_error() {
    for discover in [
        rejected(-32022),
        answer(json!({"supportedVersions": ["2099-01-01"], "capabilities": {}})),
        answer(json!({"capabilities": {}})),
    ] {
        let (client, server) = stdio_server(move |request| {
            Some(match request["method"].as_str().unwrap() {
                "initialize" => rejected(-32600),
                _ => discover.clone(),
            })
        });
        let error = client.initialize().await.unwrap_err();
        assert_eq!(error.downcast_ref::<McpRpcError>().unwrap().code, -32600);
        assert_eq!(
            methods(&finish(client, server).await),
            ["initialize", "server/discover"]
        );
    }
}

/// Silence is not a verdict on the protocol version.
#[tokio::test(start_paused = true)]
async fn a_handshake_timeout_is_not_followed_by_a_probe() {
    let (client, server) = stdio_server(|_| None);
    let error = format!("{:#}", client.initialize().await.unwrap_err());
    assert!(error.contains("no response within"), "{error}");
    assert_eq!(methods(&finish(client, server).await), ["initialize"]);
}

/// A connected handshake-free client whose `tools/call` and `resources/read`
/// answers come from `reply`.
async fn stdio_modern(
    reply: impl Fn(&Value) -> Option<Value> + Send + 'static,
) -> (McpClient, tokio::task::JoinHandle<Vec<Value>>) {
    let (client, server) = stdio_server(move |request| match request["method"].as_str() {
        Some("initialize") => Some(rejected(-32601)),
        Some("server/discover") => Some(answer(discovered())),
        _ => reply(request),
    });
    client.initialize().await.unwrap();
    (client, server)
}

#[tokio::test]
async fn state_only_results_are_retried_with_the_state_echoed() {
    let (client, server) = stdio_modern(|request| {
        let state =
            |state: &str| answer(json!({"resultType": "input_required", "requestState": state}));
        Some(match request["params"]["requestState"].as_str() {
            None => state("one \u{1F511}"),
            Some("one \u{1F511}") => state("two"),
            Some("two") => state("three"),
            Some(_) => match request["method"].as_str().unwrap() {
                "tools/call" => answer(text("done")),
                _ => answer(json!({"contents": [{"uri": "x:/a", "text": "body"}]})),
            },
        })
    })
    .await;
    assert_eq!(
        client.call_tool("t", &json!({"a": 1})).await.unwrap(),
        "done"
    );
    let read = client.read_resource("x:/a").await.unwrap();
    assert_eq!(read.contents[0].text.as_deref(), Some("body"));

    let seen = finish(client, server).await;
    let calls: Vec<_> = seen[2..6]
        .iter()
        .map(|call| {
            assert_eq!(call["params"]["arguments"], json!({"a": 1}));
            assert_eq!(call["params"]["_meta"], meta());
            (
                call["id"].as_u64().unwrap(),
                call["params"].get("requestState").cloned(),
            )
        })
        .collect();
    assert_eq!(
        calls,
        [
            (3, None),
            (4, Some(json!("one \u{1F511}"))),
            (5, Some(json!("two"))),
            (6, Some(json!("three"))),
        ]
    );
}

#[tokio::test]
async fn results_that_are_not_an_answer_fail_the_call() {
    for (result, sent, expected) in [
        (
            json!({"resultType": "input_required", "requestState": "again"}),
            4,
            "gave up after 3 retries",
        ),
        (
            json!({"resultType": "input_required", "requestState": "s", "inputRequests": {
                "who": {"method": "elicitation/create", "params": {"message": "name?"}},
            }}),
            1,
            "interactive input (elicitation/create)",
        ),
        (json!({"resultType": "task", "content": []}), 1, "\"task\""),
    ] {
        for read in [false, true] {
            let reply = result.clone();
            let (client, server) = stdio_modern(move |_| Some(answer(reply.clone()))).await;
            let error = if read {
                client.read_resource("x:/a").await.unwrap_err()
            } else {
                client.call_tool("t", &json!({})).await.unwrap_err()
            };
            assert!(
                error.downcast_ref::<McpToolCallError>().is_some(),
                "the server itself is fine: {error}"
            );
            assert!(error.to_string().contains(expected), "{error}");
            assert_eq!(finish(client, server).await.len(), 2 + sent);
        }
    }
}

/// Not every server has tools. One that declares none may refuse to list them;
/// one that declares them may not.
#[tokio::test]
async fn a_server_without_tools_lists_none() {
    for (capabilities, connects) in [
        (json!({"resources": {}}), true),
        (json!({"tools": {}, "resources": {}}), false),
    ] {
        let (client, server) = stdio_server(move |request| {
            Some(match request["method"].as_str() {
                Some("server/discover") => answer(json!({
                    "supportedVersions": ["2026-07-28"], "capabilities": capabilities,
                })),
                _ => rejected(-32601),
            })
        });
        client.initialize().await.unwrap();
        let listed = client.list_tools().await;
        assert_eq!(listed.ok().map(|tools| tools.len()), connects.then_some(0));
        finish(client, server).await;
    }
}

#[tokio::test]
async fn abandoned_stdio_call_still_sends_a_cancellation() {
    let (client, server) = stdio_modern(|_| None).await;
    let abandoned =
        tokio::time::timeout(Duration::from_millis(50), client.call_tool("t", &json!({}))).await;
    assert!(abandoned.is_err());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let seen = finish(client, server).await;
    assert_eq!(
        (&seen[3]["method"], &seen[3]["params"]["requestId"]),
        (&json!("notifications/cancelled"), &json!(3))
    );
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

fn header(request: &Request, name: &str) -> Option<String> {
    let mut values = request.headers.get_all(name).iter();
    let value = values.next()?.to_str().unwrap().to_string();
    assert!(values.next().is_none(), "{name} sent twice");
    match value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
    {
        Some(encoded) => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            Some(String::from_utf8(bytes).unwrap())
        }
        None => Some(value),
    }
}

/// A server of the new revision only: no `initialize`, and 400 with `-32020`
/// for any mirrored header that disagrees with the body.
struct ModernHttp<F>(F);

impl<F: Fn(&Request, &Value) -> Option<ResponseTemplate> + Send + Sync> Respond for ModernHttp<F> {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let reply = |status: u16, mut message: Value| {
            message["jsonrpc"] = json!("2.0");
            message["id"] = body["id"].clone();
            ResponseTemplate::new(status)
                // Must be ignored, not echoed.
                .insert_header("mcp-session-id", "minted")
                .set_body_json(message)
        };
        let params = &body["params"];
        let version = &params["_meta"]["io.modelcontextprotocol/protocolVersion"];
        let method = body["method"].as_str().unwrap();
        let name = match method {
            "tools/call" => params["name"].as_str(),
            "resources/read" => params["uri"].as_str(),
            _ => None,
        };
        if version != "2026-07-28"
            || header(request, "mcp-protocol-version").as_deref() != version.as_str()
            || header(request, "mcp-method").as_deref() != Some(method)
            || header(request, "mcp-name").as_deref() != name
            || request.headers.contains_key("mcp-session-id")
        {
            return reply(400, rejected(-32020));
        }
        if let Some(response) = (self.0)(request, &body) {
            return response;
        }
        match method {
            "server/discover" => reply(200, answer(discovered())),
            "tools/list" => reply(200, answer(json!({"tools": [tool()]}))),
            "tools/call" => reply(200, answer(text("hi"))),
            "resources/read" => reply(
                200,
                answer(json!({"contents": [{"uri": params["uri"], "text": "body"}]})),
            ),
            _ => reply(404, rejected(-32601)),
        }
    }
}

fn tool() -> Value {
    json!({"name": "wetter für", "inputSchema": {"type": "object", "properties": {
        "region": {"type": "string", "x-mcp-header": "Region"},
        "target": {"type": "object", "properties": {
            "shard": {"type": "integer", "x-mcp-header": "Shard"},
        }},
        "plain": {"type": "string"},
    }}})
}

async fn http_server(respond: impl Respond + 'static) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    server
}

fn http_client(server: &MockServer) -> McpClient {
    // A configured header must not shadow the one derived from the body.
    let headers = BTreeMap::from([("Mcp-Method".to_string(), "configured".to_string())]);
    McpClient::http(server.uri(), headers, None).unwrap()
}

async fn http_methods(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            body["method"].as_str().unwrap().to_string()
        })
        .collect()
}

#[tokio::test]
async fn http_server_without_a_handshake_gets_matching_headers() {
    let server = http_server(ModernHttp(|_: &Request, _: &Value| None)).await;
    let client = http_client(&server);
    client.initialize().await.unwrap();
    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools[0].invalid, None);
    let arguments = json!({"region": " süd ", "target": {"shard": -7}, "plain": "x"});
    assert_eq!(
        client.call_tool("wetter für", &arguments).await.unwrap(),
        "hi"
    );
    client.call_tool("wetter für", &json!({})).await.unwrap();
    let read = client.read_resource("file:///ä b").await.unwrap();
    assert_eq!(read.contents[0].text.as_deref(), Some("body"));

    assert_eq!(
        http_methods(&server).await,
        [
            "initialize",
            "server/discover",
            "tools/list",
            "tools/call",
            "tools/call",
            "resources/read",
        ]
    );
    let requests = server.received_requests().await.unwrap();
    let params = |request: &Request| {
        let mut names: Vec<_> = request
            .headers
            .keys()
            .map(|name| name.to_string())
            .filter(|name| name.starts_with("mcp-param-"))
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|name| (name.clone(), header(request, &name).unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        params(&requests[3]),
        [
            ("mcp-param-region".to_string(), " süd ".to_string()),
            ("mcp-param-shard".to_string(), "-7".to_string()),
        ]
    );
    assert_eq!(params(&requests[4]), []);
}

/// Old and dual servers over HTTP: session and version ride every request, and
/// nothing of the new revision appears.
#[tokio::test]
async fn http_handshake_server_sees_the_same_requests_as_before() {
    let server = http_server(|request: &Request| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        let result = match body["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
            "tools/list" => json!({"tools": [tool(), {"name": "n", "inputSchema": {
                "properties": {"n": {"type": "number", "x-mcp-header": "N"}},
            }}]}),
            "tools/call" => json!({"content": []}),
            _ => return ResponseTemplate::new(202),
        };
        ResponseTemplate::new(200)
            .insert_header("mcp-session-id", "s1")
            .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
    })
    .await;
    let client = McpClient::http(server.uri(), BTreeMap::new(), None).unwrap();
    client.initialize().await.unwrap();
    let tools = client.list_tools().await.unwrap();
    assert!(tools.iter().all(|tool| tool.invalid.is_none()));
    client
        .call_tool("wetter für", &json!({"region": "eu"}))
        .await
        .unwrap();
    let seen: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| {
            let mut headers: Vec<_> = request
                .headers
                .iter()
                .filter(|(name, _)| name.as_str().starts_with("mcp-"))
                .map(|(name, value)| format!("{name}: {}", value.to_str().unwrap()))
                .collect();
            headers.sort();
            (
                serde_json::from_slice::<Value>(&request.body).unwrap(),
                headers,
            )
        })
        .collect();
    let session = || {
        vec![
            "mcp-protocol-version: 2025-06-18".to_string(),
            "mcp-session-id: s1".to_string(),
        ]
    };
    assert_eq!(
        seen,
        [
            (
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "kloop", "version": env!("CARGO_PKG_VERSION")},
                }}),
                vec![]
            ),
            (
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                session()
            ),
            (
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
                session()
            ),
            (
                json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                       "params": {"name": "wetter für", "arguments": {"region": "eu"}}}),
                session()
            ),
        ]
    );
}

#[tokio::test]
async fn only_a_version_shaped_http_rejection_is_probed() {
    for (status, probed) in [
        (400, true),
        (404, true),
        (401, false),
        (403, false),
        (500, false),
    ] {
        let server = http_server(ResponseTemplate::new(status).set_body_string("nope")).await;
        let client = http_client(&server);
        let error = format!("{:#}", client.initialize().await.unwrap_err());
        let expected = match status {
            401 => "authentication".to_string(),
            _ => format!("mcp http {status}"),
        };
        assert!(error.contains(&expected), "{error}");
        assert_eq!(
            http_methods(&server)
                .await
                .contains(&"server/discover".to_string()),
            probed,
            "{status}"
        );
    }
}

/// The server's definition moved on: the call is not replayed, and the catalog
/// owner is told to list again. Only calls carry parameter headers, so the
/// same code on another method is an ordinary error.
#[tokio::test]
async fn a_header_mismatch_asks_for_a_new_catalog_without_replaying() {
    let server = http_server(ModernHttp(|_: &Request, body: &Value| {
        matches!(
            body["method"].as_str(),
            Some("tools/call" | "resources/read")
        )
        .then(|| {
            ResponseTemplate::new(400).set_body_json(json!({
                "jsonrpc": "2.0", "id": body["id"],
                "error": {"code": -32020, "message": "Mcp-Param-Zone is missing"},
            }))
        })
    }))
    .await;
    let client = http_client(&server);
    let health = client.subscribe_health().unwrap();
    client.initialize().await.unwrap();
    client.list_tools().await.unwrap();

    let error = client.read_resource("x:/a").await.unwrap_err();
    assert!(error.downcast_ref::<McpRpcError>().is_some());
    assert_eq!(health.borrow().catalog_revision, 0);

    let error = client
        .call_tool("wetter für", &json!({}))
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<McpCatalogOutdated>().is_some());
    assert!(error.to_string().contains("Mcp-Param-Zone is missing"));
    assert!(error.to_string().contains("did not run"));
    assert_eq!(health.borrow().catalog_revision, 1);
    assert_eq!(
        http_methods(&server).await[2..],
        ["tools/list", "resources/read", "tools/call"]
    );
}

/// The first round was accepted and may have done its work; only the rejected
/// round is known not to have run.
#[tokio::test]
async fn a_header_mismatch_while_continuing_does_not_claim_nothing_ran() {
    let server = http_server(ModernHttp(|_: &Request, body: &Value| {
        (body["method"] == "tools/call").then(|| {
            let (status, mut message) = match body["params"].get("requestState") {
                None => (
                    200,
                    answer(json!({"resultType": "input_required", "requestState": "s"})),
                ),
                Some(_) => (400, rejected(-32020)),
            };
            message["id"] = body["id"].clone();
            ResponseTemplate::new(status).set_body_json(message)
        })
    }))
    .await;
    let client = http_client(&server);
    client.initialize().await.unwrap();
    let error = client.call_tool("t", &json!({})).await.unwrap_err();
    assert!(
        error
            .downcast_ref::<McpCatalogOutdated>()
            .unwrap()
            .continued
    );
    let error = error.to_string();
    assert!(error.contains("may have taken effect"), "{error}");
    assert!(
        !error.contains("did not run") && !error.contains("retrying"),
        "{error}"
    );
}

/// There is no session to have expired: a 404 names a missing method.
#[tokio::test]
async fn http_404_is_an_answer_and_never_a_new_handshake() {
    let server = http_server(ModernHttp(|_: &Request, _: &Value| None)).await;
    let secret = BTreeMap::from([("X-Key".to_string(), "rejected".to_string())]);
    let client = McpClient::http(server.uri(), secret, None).unwrap();
    client.initialize().await.unwrap();
    let error = client.list_resources().await.unwrap_err();
    let rpc = error.downcast_ref::<McpRpcError>().unwrap();
    assert_eq!(
        (rpc.code, rpc.message.as_str()),
        (-32601, "[redacted]"),
        "an error body may echo a credential"
    );
    assert_eq!(
        http_methods(&server).await,
        ["initialize", "server/discover", "resources/list"]
    );
}

#[tokio::test]
async fn invalid_and_duplicate_definitions_do_not_disturb_the_others() {
    let server = http_server(ModernHttp(|_: &Request, body: &Value| {
        (body["method"] == "tools/list").then(|| {
            let with =
                |schema: Value| json!({"name": "t", "inputSchema": {"properties": {"p": schema}}});
            ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0", "id": body["id"], "result": {"tools": [
                    with(json!({"type": "number", "x-mcp-header": "Bad"})),
                    with(json!({"type": "string", "x-mcp-header": "Kept"})),
                    with(json!({"type": "string", "x-mcp-header": "Later"})),
                ]},
            }))
        })
    }))
    .await;
    let client = http_client(&server);
    client.initialize().await.unwrap();
    let tools = client.list_tools().await.unwrap();
    let valid: Vec<_> = tools.iter().map(|tool| tool.invalid.is_none()).collect();
    assert_eq!(valid, [false, true, true]);
    client.call_tool("t", &json!({"p": "v"})).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let call = requests.last().unwrap();
    assert_eq!(header(call, "mcp-param-kept").as_deref(), Some("v"));
    assert_eq!(header(call, "mcp-param-later"), None);
}

/// Giving up closes the response stream. That is the whole cancellation: no
/// further connection, hence no `notifications/cancelled`, follows.
#[tokio::test]
async fn abandoned_http_call_closes_its_stream_and_posts_nothing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = McpClient::http(url, BTreeMap::new(), None).unwrap();
    let methods = Mutex::new(Vec::new());

    let serve = async {
        // One connection per request; `Connection: close` keeps them apart.
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let body = read_http_body(&mut stream).await;
            let method = body["method"].as_str().unwrap().to_string();
            methods.lock().unwrap().push(method.clone());
            let (status, message) = match method.as_str() {
                "initialize" => ("400 Bad Request", rejected(-32601)),
                "server/discover" => ("200 OK", answer(discovered())),
                _ => {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n: open\n\n",
                        )
                        .await
                        .unwrap();
                    return stream;
                }
            };
            let mut message = message;
            message["id"] = body["id"].clone();
            let message = message.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{message}",
                message.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    };
    let call = async {
        client.initialize().await.unwrap();
        let arguments = json!({});
        let call = client.call_tool("t", &arguments);
        tokio::time::timeout(Duration::from_millis(200), call).await
    };
    let (mut stream, abandoned) = tokio::join!(serve, call);
    assert!(abandoned.is_err(), "the call must still have been waiting");

    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest))
        .await
        .expect("the client must close the stream")
        .ok();
    let extra = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(extra.is_err(), "nothing may follow the closed stream");
    assert_eq!(
        *methods.lock().unwrap(),
        ["initialize", "server/discover", "tools/call"]
    );
}

async fn read_http_body(stream: &mut tokio::net::TcpStream) -> Value {
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 4096];
        let read = stream.read(&mut chunk).await.unwrap();
        assert_ne!(read, 0, "request ended early");
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
            && let Ok(body) = serde_json::from_slice(&bytes[end + 4..])
        {
            return body;
        }
    }
}
