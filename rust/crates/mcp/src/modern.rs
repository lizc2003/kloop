//! The handshake-free protocol revision (MCP spec 2026-07-28): what each
//! request carries, how a server is recognised as speaking it, the parameter
//! headers a tool may ask for, and the result types that are not a final
//! answer. No I/O here; [`crate::McpClient`] drives it over either transport.

use anyhow::Result;
use anyhow::bail;
use base64::Engine;
use kloop_protocol::clip_chars;
use serde_json::Value;
use serde_json::json;

use crate::McpHttpStatusError;
use crate::McpRpcError;
use crate::McpToolCallError;

pub(crate) const PROTOCOL_VERSION: &str = "2026-07-28";

/// The server's copy of a tool definition asks for headers this client did not
/// send (or sent differently): our catalog is out of date.
pub(crate) const HEADER_MISMATCH: i64 = -32020;

/// How often a server may answer "ask again with this state" before the call
/// is reported as failed.
pub(crate) const MAX_STATE_RETRIES: usize = 3;

const PARAM_HEADER_KEY: &str = "x-mcp-header";
/// Servers commonly refuse requests with about this many headers, and
/// `HeaderMap` panics far beyond it.
const MAX_PARAM_HEADERS: usize = 100;
/// JSON Schema integers must survive a JavaScript peer (±(2^53 − 1)).
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// Every request states its version, client and capabilities; there is no
/// connection state for the server to look them up in.
pub(crate) fn with_meta(mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientInfo": crate::client_info(),
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    params
}

/// Whether a failed `initialize` can mean "this server has no handshake".
/// Auth failures, server errors and timeouts say nothing about the version.
pub(crate) fn may_lack_handshake(error: &anyhow::Error) -> bool {
    if error.downcast_ref::<McpRpcError>().is_some() {
        return true;
    }
    error
        .downcast_ref::<McpHttpStatusError>()
        .is_some_and(|error| matches!(error.status, 400 | 404))
}

pub(crate) fn supports_version(discovered: &Value) -> bool {
    discovered["supportedVersions"]
        .as_array()
        .is_some_and(|versions| versions.iter().any(|version| version == PROTOCOL_VERSION))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResultKind {
    Complete,
    /// Send the same request again, echoing this opaque state.
    Continue(String),
}

/// Only `complete` (or no type at all) is an answer. Anything else must not
/// reach the callers: an `input_required` result has no content, and would
/// read as a call that succeeded and returned nothing.
pub(crate) fn result_kind(method: &str, result: &Value) -> Result<ResultKind> {
    let failure = |message: String| Err(anyhow::Error::new(McpToolCallError { message }));
    match result.get("resultType") {
        None | Some(Value::Null) => Ok(ResultKind::Complete),
        Some(Value::String(kind)) if kind == "complete" => Ok(ResultKind::Complete),
        Some(Value::String(kind)) if kind == "input_required" => {
            if !matches!(method, "tools/call" | "resources/read") {
                bail!("{method}: the server asked for input this request cannot carry");
            }
            let requests = result["inputRequests"]
                .as_object()
                .filter(|requests| !requests.is_empty());
            if let Some(requests) = requests {
                // Only names the spec defines are repeated to the model.
                let kinds: Vec<&str> =
                    ["elicitation/create", "sampling/createMessage", "roots/list"]
                        .into_iter()
                        .filter(|kind| requests.values().any(|request| request["method"] == *kind))
                        .collect();
                let kinds = if kinds.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", kinds.join(", "))
                };
                return failure(format!(
                    "the MCP server needs interactive input{kinds} to finish this request, \
                     which kloop does not support; the request did not complete"
                ));
            }
            match result["requestState"].as_str() {
                Some(state) => Ok(ResultKind::Continue(state.to_string())),
                None => failure(
                    "the MCP server said it needs more input but not what; \
                     the request did not complete"
                        .to_string(),
                ),
            }
        }
        Some(other) => failure(format!(
            "the MCP server answered with a result type kloop does not know: {}",
            clip_chars(&format!("{other:?}"), 80, "…")
        )),
    }
}

/// One tool parameter the server wants repeated as an HTTP header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParamHeader {
    /// Full header name, `Mcp-Param-` prefix included.
    name: String,
    /// `properties` keys from the arguments root to the value.
    path: Vec<String>,
}

/// Collect a tool's header annotations. `Err` is the reason the definition is
/// invalid; the spec then requires dropping the tool, not just the header.
pub(crate) fn param_headers(schema: &Value) -> std::result::Result<Vec<ParamHeader>, String> {
    let mut found = Vec::new();
    visit(schema, &mut Vec::new(), /*reachable*/ true, &mut found)?;
    Ok(found)
}

fn visit(
    node: &Value,
    path: &mut Vec<String>,
    reachable: bool,
    found: &mut Vec<ParamHeader>,
) -> std::result::Result<(), String> {
    let Some(schema) = node.as_object() else {
        return Ok(());
    };
    if let Some(annotation) = schema.get(PARAM_HEADER_KEY) {
        let at = path.join(".");
        if !reachable || path.is_empty() {
            return Err(format!(
                "{PARAM_HEADER_KEY} at {at:?} is not on a plainly nested property"
            ));
        }
        let suffix = annotation
            .as_str()
            .filter(|name| !name.is_empty() && name.bytes().all(is_token_byte))
            .ok_or_else(|| format!("{PARAM_HEADER_KEY} at {at:?} is not a valid header name"))?;
        if !matches!(
            schema.get("type").and_then(Value::as_str),
            Some("string" | "integer" | "boolean")
        ) {
            return Err(format!(
                "{PARAM_HEADER_KEY} at {at:?} is on a parameter that is not a string, integer or boolean"
            ));
        }
        let name = format!("Mcp-Param-{suffix}");
        if found
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case(&name))
        {
            return Err(format!("{PARAM_HEADER_KEY} {suffix:?} is used twice"));
        }
        if found.len() == MAX_PARAM_HEADERS {
            return Err(format!(
                "more than {MAX_PARAM_HEADERS} parameters are marked {PARAM_HEADER_KEY}"
            ));
        }
        found.push(ParamHeader {
            name,
            path: path.clone(),
        });
    }
    for (keyword, value) in schema {
        match keyword.as_str() {
            "properties" => {
                for (name, child) in value.as_object().into_iter().flatten() {
                    path.push(name.clone());
                    visit(child, path, reachable, found)?;
                    path.pop();
                }
            }
            // Instance data, where the key would be an ordinary field.
            PARAM_HEADER_KEY | "const" | "default" | "enum" | "examples" => {}
            // Keyed by arbitrary names, which are not keywords themselves.
            "$defs" | "definitions" | "dependentSchemas" | "patternProperties" => {
                for child in value.as_object().into_iter().flat_map(|map| map.values()) {
                    visit(child, path, /*reachable*/ false, found)?;
                }
            }
            _ => match value {
                Value::Array(children) => {
                    for child in children {
                        visit(child, path, /*reachable*/ false, found)?;
                    }
                }
                other => visit(other, path, /*reachable*/ false, found)?,
            },
        }
    }
    Ok(())
}

/// RFC 9110 `tchar`.
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// The headers for one call. An absent or `null` argument sends none. A value
/// with no header form is the model's mistake and is reported before anything
/// is sent.
pub(crate) fn mirrored_params(
    headers: &[ParamHeader],
    arguments: &Value,
) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for header in headers {
        let value = header
            .path
            .iter()
            .try_fold(arguments, |node, key| node.get(key));
        let text = match value {
            None | Some(Value::Null) => continue,
            Some(Value::String(text)) => Some(text.clone()),
            Some(Value::Bool(flag)) => Some(flag.to_string()),
            Some(Value::Number(number)) => number
                .as_i64()
                // 42.0 is an integer in JSON Schema.
                .or_else(|| {
                    number
                        .as_f64()
                        .filter(|float| {
                            float.fract() == 0.0 && float.abs() <= MAX_SAFE_INTEGER as f64
                        })
                        .map(|float| float as i64)
                })
                .filter(|integer| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(integer))
                .map(|integer| integer.to_string()),
            Some(Value::Array(_) | Value::Object(_)) => None,
        };
        let Some(text) = text else {
            return Err(anyhow::Error::new(McpToolCallError {
                message: format!(
                    "argument {:?} must be a string, a boolean, or an integer within ±(2^53−1); \
                     nothing was sent to the MCP server",
                    header.path.join(".")
                ),
            }));
        };
        out.push((header.name.clone(), encode_header_value(&text)));
    }
    Ok(out)
}

/// A value that field parsing would alter or reject travels as Base64 in the
/// spec's sentinel form, and so does one that already looks like a sentinel.
/// So does an empty value, as in the official SDK: intermediaries drop empty
/// headers.
pub(crate) fn encode_header_value(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
        && !text.starts_with([' ', '\t'])
        && !text.ends_with([' ', '\t'])
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    if plain {
        return text.to_string();
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    format!("=?base64?{encoded}?=")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_values_follow_the_spec_encoding_table() {
        for (value, encoded) in [
            ("us-west1", "us-west1"),
            ("a\tb c", "a\tb c"),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
            ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
            ("", "=?base64??="),
        ] {
            assert_eq!(encode_header_value(value), encoded, "{value:?}");
        }
    }

    #[test]
    fn annotations_are_collected_through_nested_properties_only() {
        let headers = param_headers(&json!({
            "type": "object",
            "properties": {
                "region": {"type": "string", "x-mcp-header": "Region"},
                "target": {"type": "object", "properties": {
                    "shard": {"type": "integer", "x-mcp-header": "Shard"},
                    "dry": {"type": "boolean", "x-mcp-header": "Dry"},
                }},
                // A parameter that happens to have this name is no annotation.
                "x-mcp-header": {"type": "object", "default": {"x-mcp-header": "data"}},
            },
        }))
        .unwrap();
        let mut mirrored = mirrored_params(
            &headers,
            &json!({"region": "eu", "target": {"shard": 42.0, "dry": false}}),
        )
        .unwrap();
        mirrored.sort();
        assert_eq!(
            mirrored,
            [
                ("Mcp-Param-Dry".to_string(), "false".to_string()),
                ("Mcp-Param-Region".to_string(), "eu".to_string()),
                ("Mcp-Param-Shard".to_string(), "42".to_string()),
            ]
        );
        assert_eq!(
            mirrored_params(&headers, &json!({"region": null, "target": "x"})).unwrap(),
            []
        );
    }

    #[test]
    fn invalid_annotations_reject_the_definition() {
        let property = |schema: Value| json!({"properties": {"p": schema}});
        for schema in [
            json!({"type": "string", "x-mcp-header": "Root"}),
            property(json!({"type": "string", "x-mcp-header": ""})),
            property(json!({"type": "string", "x-mcp-header": 7})),
            property(json!({"type": "string", "x-mcp-header": "a b"})),
            property(json!({"type": "string", "x-mcp-header": "a\r\nb"})),
            property(json!({"type": "number", "x-mcp-header": "N"})),
            property(json!({"type": "object", "x-mcp-header": "N"})),
            property(json!({"x-mcp-header": "N"})),
            property(json!({"items": {"type": "string", "x-mcp-header": "N"}})),
            property(json!({"anyOf": [{"type": "string", "x-mcp-header": "N"}]})),
            json!({"$defs": {"d": {"type": "string", "x-mcp-header": "N"}}}),
            json!({"then": {"properties": {"p": {"type": "string", "x-mcp-header": "N"}}}}),
            json!({"properties": {
                "a": {"type": "string", "x-mcp-header": "Same"},
                "b": {"type": "string", "x-mcp-header": "sAME"},
            }}),
        ] {
            assert!(param_headers(&schema).is_err(), "{schema}");
        }
    }

    #[test]
    fn a_definition_may_not_mark_an_unbounded_number_of_parameters() {
        let marked = |count: usize| {
            let properties: serde_json::Map<String, Value> = (0..count)
                .map(|n| {
                    let schema = json!({"type": "string", "x-mcp-header": format!("H{n}")});
                    (format!("p{n}"), schema)
                })
                .collect();
            param_headers(&json!({"properties": properties}))
        };
        assert_eq!(marked(MAX_PARAM_HEADERS).unwrap().len(), MAX_PARAM_HEADERS);
        assert!(marked(MAX_PARAM_HEADERS + 1).is_err());
    }

    #[test]
    fn arguments_without_a_header_form_are_refused_locally() {
        let headers = param_headers(&json!({
            "properties": {"n": {"type": "integer", "x-mcp-header": "N"}},
        }))
        .unwrap();
        for value in [
            json!(1_i64 << 53),
            json!(u64::MAX),
            json!(1e300),
            json!(1.5),
            json!([1]),
            json!({}),
        ] {
            let error = mirrored_params(&headers, &json!({"n": value})).unwrap_err();
            assert!(error.downcast_ref::<McpToolCallError>().is_some());
        }
        assert_eq!(
            mirrored_params(&headers, &json!({"n": -MAX_SAFE_INTEGER})).unwrap(),
            [("Mcp-Param-N".to_string(), "-9007199254740991".to_string())]
        );
    }

    #[test]
    fn only_a_complete_result_is_an_answer() {
        let kind = |result: Value| result_kind("tools/call", &result);
        for complete in [
            json!({}),
            json!({"resultType": null}),
            json!({"resultType": "complete"}),
        ] {
            assert_eq!(kind(complete).unwrap(), ResultKind::Complete);
        }
        assert_eq!(
            kind(json!({"resultType": "input_required", "requestState": "s"})).unwrap(),
            ResultKind::Continue("s".into())
        );
        for (result, expected) in [
            (
                json!({"resultType": "input_required", "requestState": "s",
                       "inputRequests": {"q": {"method": "elicitation/create"}}}),
                "interactive input (elicitation/create)",
            ),
            (json!({"resultType": "input_required"}), "but not what"),
            (json!({"resultType": "task"}), "\"task\""),
            (json!({"resultType": 3}), "does not know"),
        ] {
            let error = kind(result).unwrap_err();
            assert!(error.downcast_ref::<McpToolCallError>().is_some());
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert!(
            result_kind(
                "tools/list",
                &json!({"resultType": "input_required", "requestState": "s"})
            )
            .is_err()
        );
    }
}
