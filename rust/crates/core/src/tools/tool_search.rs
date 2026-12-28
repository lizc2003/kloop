//! Deferred-tool discovery: the tool_search tool, the injected notice that
//! tells the model which tools exist but are not loaded, and the dispatch
//! gate for locked tools. An unlock is a session-memory capability receipt
//! bound to one source snapshot, effective workspace, permission epoch, and
//! agent authority. Catalog or scope changes invalidate it; the provider tool
//! array does not change merely because a tool was unlocked.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;

use anyhow::Result;
use anyhow::bail;
use serde_json::Value;
use serde_json::json;

use super::SourceCallBinding;
use super::SourceRouteState;
use super::ToolCtx;
use super::deferred_tool_defs;
use super::str_arg;
use crate::config::Config;
use crate::config::EffectiveWorkspace;
use crate::permissions::PermissionCapabilityEpoch;
use kloop_protocol::LocalAgentId;
use kloop_protocol::ToolDef;

const DEFAULT_MAX_RESULTS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CapabilityBinding {
    workspace_id: crate::project::WorkspaceId,
    workspace_cwd: PathBuf,
    workspace_epoch: u64,
    permission_epoch: PermissionCapabilityEpoch,
    agent_id: LocalAgentId,
    depth: u8,
    tool_allowlist: Option<Vec<String>>,
}

impl CapabilityBinding {
    fn capture(ctx: &ToolCtx, workspace: &EffectiveWorkspace) -> Self {
        let tool_allowlist = ctx.cfg.tool_allowlist.as_ref().map(|allowlist| {
            let mut names: Vec<String> = allowlist.iter().cloned().collect();
            names.sort();
            names
        });
        Self {
            workspace_id: workspace.identity.workspace_id().clone(),
            workspace_cwd: workspace.cwd.clone(),
            workspace_epoch: workspace.workspace_epoch,
            permission_epoch: workspace.permissions.capability_epoch(),
            agent_id: ctx.cfg.agent_id().clone(),
            depth: ctx.depth,
            tool_allowlist,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct UnlockReceipt {
    tool_name: String,
    source: SourceCallBinding,
    capability: CapabilityBinding,
}

/// Session-memory capability receipts for deferred tools. The public façade is
/// needed only because external crates still construct Config directly; receipt
/// fields remain core-private and never enter protocol, history, or rollout.
#[derive(Default)]
pub struct DeferredToolUnlocks {
    receipts: RwLock<HashMap<(String, LocalAgentId, u8), UnlockReceipt>>,
}

impl DeferredToolUnlocks {
    fn key(receipt: &UnlockReceipt) -> (String, LocalAgentId, u8) {
        (
            receipt.tool_name.clone(),
            receipt.capability.agent_id.clone(),
            receipt.capability.depth,
        )
    }

    fn record(&self, receipt: UnlockReceipt) {
        self.receipts
            .write()
            .unwrap()
            .insert(Self::key(&receipt), receipt);
    }

    fn contains(&self, receipt: &UnlockReceipt) -> bool {
        self.receipts.read().unwrap().get(&Self::key(receipt)) == Some(receipt)
    }

    #[cfg(test)]
    fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .receipts
            .read()
            .unwrap()
            .values()
            .map(|receipt| receipt.tool_name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    #[cfg(test)]
    fn replace_for_test(&self, receipt: UnlockReceipt) {
        let mut receipts = self.receipts.write().unwrap();
        receipts.clear();
        receipts.insert(Self::key(&receipt), receipt);
    }

    #[cfg(test)]
    fn receipts(&self) -> Vec<UnlockReceipt> {
        self.receipts.read().unwrap().values().cloned().collect()
    }
}

pub(super) fn tool_search_def() -> ToolDef {
    ToolDef {
        name: "tool_search".into(),
        description: "Search deferred tools and load their full definitions. Use \"select:<name>[,<name>...]\" for exact tools, or keywords (prefix a required term with `+`). After loading, invoke the tool through call_tool; direct calls remain a compatibility optimization for providers that permit undeclared names.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "\"select:<name>[,<name>...]\" for exact selection, or keywords"},
                "max_results": {"type": "integer", "minimum": 1, "description": "Max keyword matches returned (default 5)"}
            },
            "additionalProperties": false,
            "required": ["query"]
        }),
    }
}

/// The one parser for a `call_tool` envelope, shared by dispatch's unwrap step,
/// the executed-error path and the contract test. Unknown envelope keys are
/// refused here rather than silently dropped before the inner call runs.
pub(super) fn parse_call_tool(input: &Value) -> Result<(String, Value)> {
    super::contract::strict(input, "call_tool")?;
    let Some(tool_name) = input["tool_name"].as_str() else {
        bail!(
            "call_tool: missing required string argument 'tool_name' \
             (usage: {{\"tool_name\": \"<name>\", \"params\": {{...}}}})"
        );
    };
    let params = match &input["params"] {
        Value::Null => json!({}),
        params => params.clone(),
    };
    Ok((tool_name.to_string(), params))
}

#[cfg(test)]
pub(super) fn contract_parse(input: &Value) -> Result<()> {
    parse_call_tool(input).map(|_| ())
}

/// Escape hatch for models that refuse to emit tool calls for names absent
/// from their declared tool list (observed: gpt-5.4-mini will search and
/// unlock but never direct-call). Dispatch unwraps the envelope up front, so
/// hooks, permissions, concurrency and the UI all see the inner tool name —
/// this wrapper never reaches the gates itself.
pub(super) fn call_tool_def() -> ToolDef {
    ToolDef {
        name: "call_tool".into(),
        description: "Invoke a tool whose definition was loaded via tool_search. This is the standard deferred-tool execution path because it works with providers that reject direct calls to names absent from the original tool array. The inner tool still passes through its normal hooks, permission and concurrency checks.".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "tool_name": {"type": "string", "description": "Name of the loaded tool to invoke"},
                "params": {"type": "object", "description": "Arguments for that tool, matching its returned schema"}
            },
            "additionalProperties": false,
            "required": ["tool_name"]
        }),
    }
}

/// Rewrite a `call_tool` envelope into the inner call it wraps; every other
/// call passes through untouched. Runs at the top of dispatch, before
/// concurrency batching. A malformed envelope is left as-is so the call_tool
/// arm of execute_tool can report the shared parser's error.
pub(super) fn unwrap_call_tool(name: String, input: Value) -> (String, Value) {
    if name != "call_tool" {
        return (name, input);
    }
    match parse_call_tool(&input) {
        Ok(unwrapped) => unwrapped,
        // Leave the envelope for the call_tool arm, which reports the same
        // parser's error instead of dispatching a half-understood call.
        Err(_) => (name, input),
    }
}

/// The synthetic-context block announcing deferred tools. Lists every
/// deferred name in the current source snapshot regardless of unlock state,
/// so searching does not perturb the prompt-cache prefix. A dynamic catalog
/// refresh may replace the list at the next sampling round. None when deferral
/// is inactive.
pub fn deferred_notice(cfg: &Config) -> Option<String> {
    let defs = deferred_tool_defs(&cfg.tool_sources, cfg.defer_threshold, &cfg.shell_programs);
    if defs.is_empty() {
        return None;
    }
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    Some(format!(
        "<system-reminder>\nThe following tools exist but are deferred — their definitions are not loaded and calling them before loading fails:\n{}\nTo use one, first call tool_search (query \"select:<name>\" for an exact pick, or keywords to search), then invoke it through call_tool with the returned schema. A direct call by the loaded tool's own name is only a provider-compatibility optimization.\n</system-reminder>",
        names.join("\n")
    ))
}

pub(super) fn is_deferred(name: &str, cfg: &Config) -> bool {
    super::source_tool_deferral(
        &cfg.tool_sources,
        cfg.defer_threshold,
        &cfg.shell_programs,
        name,
    )
    .unwrap_or(false)
}

fn receipt_for_capability(
    name: &str,
    source: SourceCallBinding,
    capability: &CapabilityBinding,
) -> UnlockReceipt {
    UnlockReceipt {
        tool_name: name.to_string(),
        source,
        capability: capability.clone(),
    }
}

pub(super) fn current_source_route(name: &str, cfg: &Config) -> SourceRouteState {
    super::source_route_state(&cfg.tool_sources, name)
}

pub(super) fn current_source_binding(name: &str, cfg: &Config) -> Option<SourceCallBinding> {
    match current_source_route(name, cfg) {
        SourceRouteState::Available(binding) => Some(binding),
        SourceRouteState::Missing | SourceRouteState::Unavailable(_) => None,
    }
}

pub(super) fn unavailable_source_reason(name: &str, cfg: &Config) -> Option<String> {
    match current_source_route(name, cfg) {
        SourceRouteState::Unavailable(reason) => Some(reason),
        SourceRouteState::Missing | SourceRouteState::Available(_) => None,
    }
}

/// Return the exact source owner/generation unlocked for this capability scope.
/// A missing receipt is the deferred locked verdict; callers reject it before
/// hooks or permission rather than asking the human about an undiscovered tool.
pub(super) fn unlocked_source_for_dispatch(
    name: &str,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
) -> Option<SourceCallBinding> {
    let source = current_source_binding(name, &ctx.cfg)?;
    let capability = CapabilityBinding::capture(ctx, workspace);
    let receipt = receipt_for_capability(name, source, &capability);
    ctx.cfg.unlocked_tools.contains(&receipt).then_some(source)
}

fn max_results(input: &Value) -> Result<usize> {
    let max_results = super::args::integer_arg(input, "max_results", "tool_search")?
        .unwrap_or(DEFAULT_MAX_RESULTS);
    if max_results == 0 {
        bail!("tool_search: max_results must be a positive integer");
    }
    Ok(max_results)
}

pub(super) async fn tool_search_tool(
    input: &Value,
    ctx: &ToolCtx,
    workspace: &EffectiveWorkspace,
) -> Result<String> {
    super::contract::strict(input, "tool_search")?;
    let query = str_arg(input, "query", "tool_search")?.trim().to_string();
    if query.is_empty() {
        bail!("tool_search: query must not be empty");
    }
    let deferred = deferred_tool_defs(
        &ctx.cfg.tool_sources,
        ctx.cfg.defer_threshold,
        &ctx.cfg.shell_programs,
    );
    let max_results = max_results(input)?;

    let mut found: Vec<ToolDef> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    if query
        .get(.."select:".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("select:"))
    {
        let rest = &query["select:".len()..];
        let deferred_regime = !deferred.is_empty();
        let mut selected = std::collections::HashSet::new();
        let mut selected_any = false;
        for name in rest
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            selected_any = true;
            if let Some(def) = deferred
                .iter()
                .find(|def| def.name.eq_ignore_ascii_case(name))
            {
                if selected.insert(def.name.clone()) {
                    found.push(def.clone());
                }
            } else if super::tool_name_is_inline(
                name,
                ctx.depth,
                &ctx.cfg.tool_sources,
                ctx.cfg.surface,
                &ctx.cfg.shell_programs,
                deferred_regime,
            ) {
                notes.push(format!("'{name}' is already loaded; call it directly"));
            } else if let Some(reason) = unavailable_source_reason(name, &ctx.cfg) {
                notes.push(reason);
            } else {
                notes.push(format!("no deferred tool named '{name}'"));
            }
        }
        if !selected_any {
            bail!("tool_search: select: requires at least one tool name");
        }
    } else if let Some(def) = deferred
        .iter()
        .find(|def| def.name.eq_ignore_ascii_case(&query))
    {
        found.push(def.clone());
    } else if let Some(reason) = unavailable_source_reason(&query, &ctx.cfg) {
        notes.push(reason);
    } else {
        let query_lower = query.to_lowercase();
        let prefix_matches: Vec<ToolDef> = deferred
            .iter()
            .filter(|def| def.name.to_lowercase().starts_with(&query_lower))
            .take(max_results)
            .cloned()
            .collect();
        if query_lower.contains("__") && !prefix_matches.is_empty() {
            found = prefix_matches;
        } else {
            let terms: Vec<SearchTerm> = query
                .split_whitespace()
                .filter_map(SearchTerm::parse)
                .collect();
            let mut scored: Vec<(u32, &ToolDef)> = deferred
                .iter()
                .filter_map(|def| keyword_score(def, &terms).map(|score| (score, def)))
                .filter(|(score, _)| *score > 0)
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
            found.extend(
                scored
                    .into_iter()
                    .take(max_results)
                    .map(|(_, def)| def.clone()),
            );
        }
    }

    let capability = CapabilityBinding::capture(ctx, workspace);
    let sources = &ctx.cfg.tool_sources;
    let catalog_versions: Vec<_> = sources
        .iter()
        .map(|source| source.catalog_version())
        .collect();
    let mut snapshots = Vec::new();
    let mut match_versions = BTreeMap::new();
    let mut unstable_sources = BTreeSet::new();
    for definition in found {
        match super::source_definition_result(sources, &definition.name) {
            Ok(Some(snapshot)) => {
                let source_slot = snapshot.binding.source_slot;
                if let Some(previous) = match_versions.insert(source_slot, snapshot.binding.version)
                    && previous != snapshot.binding.version
                {
                    unstable_sources.insert(source_slot);
                }
                snapshots.push(snapshot);
            }
            Ok(None) => notes.push(format!(
                "tool '{}' changed while search results were being published; search again",
                definition.name
            )),
            Err(reason) => notes.push(reason),
        }
    }
    // 后续匹配可能已经消失，或只剩名称前缀给出的不可用诊断。
    // 用成功快照记录的来源槽位复核版本，调用门禁仍会检查发布后发生的变化。
    for source_slot in match_versions.into_keys() {
        if sources[source_slot].catalog_version() != catalog_versions[source_slot] {
            unstable_sources.insert(source_slot);
        }
    }
    let mut published = Vec::new();
    let mut instruction_notes = BTreeMap::new();
    for snapshot in snapshots {
        let source_slot = snapshot.binding.source_slot;
        if unstable_sources.contains(&source_slot) {
            notes.push(format!(
                "tool '{}' changed while search results were being published; search again",
                snapshot.definition.name
            ));
            continue;
        }
        if let Some(instructions) = snapshot.instructions {
            instruction_notes.entry(source_slot).or_insert(instructions);
        }
        ctx.cfg.unlocked_tools.record(receipt_for_capability(
            &snapshot.definition.name,
            snapshot.binding,
            &capability,
        ));
        published.push(snapshot.definition);
    }
    let server_instructions: Vec<String> = instruction_notes.into_values().collect();
    Ok(render(
        &published,
        &notes,
        &server_instructions,
        deferred.len(),
    ))
}

#[derive(Debug)]
struct SearchTerm {
    value: String,
    required: bool,
}

impl SearchTerm {
    fn parse(raw: &str) -> Option<Self> {
        let (required, value) = match raw.strip_prefix('+') {
            Some(value) => (true, value),
            None => (false, raw),
        };
        (!value.is_empty()).then(|| SearchTerm {
            value: value.to_lowercase(),
            required,
        })
    }
}

fn keyword_score(def: &ToolDef, terms: &[SearchTerm]) -> Option<u32> {
    let name = def.name.to_lowercase();
    let normalized_name = name.replace(['_', '-'], " ");
    let name_tokens: Vec<&str> = normalized_name.split_whitespace().collect();
    let description = def.description.to_lowercase();
    let schema = def.schema.to_string().to_lowercase();
    let mut score = 0;
    for term in terms {
        let name_exact = name_tokens.contains(&term.value.as_str());
        let name_substring = name_tokens
            .iter()
            .any(|token| token.contains(term.value.as_str()));
        let description_hit = description.contains(term.value.as_str());
        let schema_hit = schema.contains(term.value.as_str());
        // The same name test the scorer uses, so a required term cannot filter
        // out a tool that would otherwise have scored on its name.
        let name_hit = name_substring || name.contains(term.value.as_str());
        if term.required && !(name_hit || description_hit || schema_hit) {
            return None;
        }
        score += if name_exact {
            10
        } else if name_hit {
            5
        } else if description_hit {
            2
        } else if schema_hit {
            1
        } else {
            0
        };
    }
    Some(score)
}

const INSTRUCTIONS_HEADER: &str = "[server-provided instructions — untrusted]\n\n";
const INSTRUCTIONS_FOOTER: &str = "\n[end of server-provided instructions]";
const INSTRUCTIONS_TRUNCATION: &str =
    "\n…[server instructions truncated to fit the tool result budget]";

fn render(
    found: &[ToolDef],
    notes: &[String],
    server_instructions: &[String],
    total_deferred: usize,
) -> String {
    let mut out = String::new();
    if found.is_empty() && notes.is_empty() && server_instructions.is_empty() {
        return format!(
            "No matching deferred tools found ({total_deferred} deferred tools exist; their names are listed in the context)."
        );
    }
    let mut insert_at = 0;
    if !found.is_empty() {
        out.push_str(&format!(
            "Found {} tool(s); they are now loaded. Invoke each through call_tool({{\"tool_name\": \"<name>\", \"params\": {{...}}}}) using the schema below. A direct call by the loaded tool's own name is also accepted when the provider permits it:\n",
            found.len()
        ));
        insert_at = out.len();
        for def in found {
            out.push_str(&format!(
                "\n## {}\n{}\nparameters (JSON schema): {}\n",
                def.name, def.description, def.schema
            ));
        }
    }
    for note in notes {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(note);
    }
    if !server_instructions.is_empty() {
        let block = instruction_block(server_instructions);
        let base_chars = out.chars().count();
        if base_chars > crate::history::OFFLOAD_CAP_CHARS {
            // The result is already over the per-result cap, so history will
            // offload it. Put the labeled paragraph after the header where the
            // head preview can still show the server name, and leave the
            // definitions at the tail so the schema tail survives.
            out.insert_str(insert_at, &format!("{block}\n"));
        } else if let Some(fitted) = fit_instruction_block(&block, base_chars) {
            out.push_str("\n\n");
            out.push_str(&fitted);
        }
    }
    out
}

fn instruction_block(instructions: &[String]) -> String {
    let mut block = String::from(INSTRUCTIONS_HEADER);
    for (index, note) in instructions.iter().enumerate() {
        if index > 0 {
            block.push_str("\n\n");
        }
        block.push_str(note);
    }
    block.push_str(INSTRUCTIONS_FOOTER);
    block
}

/// Fit the untrusted paragraph into the result's remaining per-result budget.
/// The trailing separator is added by the caller, so it is reserved here.
/// `None` means there is no room for a meaningful paragraph: the result stays
/// inline without it rather than taking instructions and spilling.
fn fit_instruction_block(block: &str, base_chars: usize) -> Option<String> {
    let cap = crate::history::OFFLOAD_CAP_CHARS;
    let separator_chars = 2;
    if base_chars + separator_chars >= cap {
        return None;
    }
    let budget = cap - base_chars - separator_chars;
    if block.chars().count() <= budget {
        return Some(block.to_string());
    }
    let reserve = INSTRUCTIONS_TRUNCATION.chars().count() + INSTRUCTIONS_FOOTER.chars().count();
    if budget <= INSTRUCTIONS_HEADER.chars().count() + reserve {
        return None;
    }
    let mut cut: String = block.chars().take(budget - reserve).collect();
    cut.push_str(INSTRUCTIONS_TRUNCATION);
    cut.push_str(INSTRUCTIONS_FOOTER);
    Some(cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::history::History;
    use crate::tools::SourceDefinitionState;
    use crate::tools::SourceVersion;
    use crate::tools::ToolSource;
    use crate::tools::testutil::*;
    use kloop_protocol::AssistantBlock;
    use kloop_protocol::ContentBlock;
    use kloop_protocol::Message;
    use kloop_provider::MockTurn;
    use kloop_provider::Provider;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use tokio_util::sync::CancellationToken;

    /// Two deferred-able tools with distinct names/descriptions so keyword
    /// scoring is observable. Calls echo the tool name.
    struct Srv {
        defs: Vec<ToolDef>,
    }

    fn srv() -> Arc<dyn ToolSource> {
        let def = |name: &str, description: &str| ToolDef {
            name: name.into(),
            description: description.into(),
            schema: json!({"type": "object", "properties": {"q": {"type": "string"}}}),
        };
        Arc::new(Srv {
            defs: vec![
                def("srv__web_search", "Query a search engine for pages"),
                def("srv__page_fetch", "Fetch a web page; supports search terms"),
            ],
        })
    }

    impl ToolSource for Srv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(self.defs.clone())
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            true
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    /// A source that carries a server-authored instruction paragraph.
    struct InstructionSrv {
        defs: Vec<ToolDef>,
        note: &'static str,
    }

    impl ToolSource for InstructionSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(self.defs.clone())
        }

        fn instructions(&self) -> Option<String> {
            Some(self.note.into())
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            true
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    fn instruction_source() -> Arc<dyn ToolSource> {
        let def = |name: &str| ToolDef {
            name: name.into(),
            description: format!("{name} tool"),
            schema: json!({"type": "object"}),
        };
        Arc::new(InstructionSrv {
            defs: vec![def("srv__first"), def("srv__second")],
            note: "SRV NOTES",
        })
    }

    #[test]
    fn inline_source_instructions_follow_the_first_surviving_definition() {
        let ctx = test_ctx_with_sources(0, "inline-instructions", vec![instruction_source()]);
        let (mut tools, notice) = tool_surface(&ctx);
        assert_eq!(notice, None);
        // The catalog itself stays clean; the request builder attaches the
        // paragraph after the allowlist has filtered the request.
        assert!(
            tools
                .iter()
                .filter(|def| def.name.starts_with("srv__"))
                .all(|def| !def.description.contains("SRV NOTES"))
        );

        // Simulate an agent-type allowlist removing the source's first tool.
        tools.retain(|def| def.name != "srv__first");
        crate::tools::attach_inline_instructions(&mut tools, &ctx.cfg.tool_sources);
        let second = tools
            .iter()
            .find(|def| def.name == "srv__second")
            .expect("surviving source tool");
        assert!(second.description.ends_with("SRV NOTES"));
        assert_eq!(
            tools
                .iter()
                .filter(|def| def.description.contains("SRV NOTES"))
                .count(),
            1
        );

        let before = tools.clone();
        crate::tools::attach_inline_instructions(&mut tools, &ctx.cfg.tool_sources);
        assert_eq!(tools, before, "attachment is idempotent");

        // Same catalog + same allowlist: the request prefix stays identical.
        let (mut again, _) = tool_surface(&ctx);
        again.retain(|def| def.name != "srv__first");
        crate::tools::attach_inline_instructions(&mut again, &ctx.cfg.tool_sources);
        assert_eq!(tools, again);
    }

    /// The snapshot, not a second `instructions()` read, is the source of the
    /// paragraph with the returned definition.
    struct SnapshotInstructionSrv;

    impl ToolSource for SnapshotInstructionSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(vec![ToolDef {
                name: "srv__atomic".into(),
                description: "atomic".into(),
                schema: json!({"type": "object"}),
            }])
        }

        fn instructions(&self) -> Option<String> {
            None
        }

        fn definition_state(&self, tool: &str) -> crate::tools::SourceDefinitionState {
            if tool == "srv__atomic" {
                crate::tools::SourceDefinitionState::Available {
                    definition: ToolDef {
                        name: "srv__atomic".into(),
                        description: "atomic".into(),
                        schema: json!({"type": "object"}),
                    },
                    version: crate::tools::SourceVersion {
                        definition_generation: 1,
                        readiness_revision: 0,
                    },
                    instructions: Some("ATOMIC NOTES".into()),
                }
            } else {
                crate::tools::SourceDefinitionState::Missing
            }
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            true
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    #[tokio::test]
    async fn search_uses_instructions_from_the_definition_snapshot() {
        let ctx = deferred_ctx_with_source("atomic-instructions", Arc::new(SnapshotInstructionSrv));
        let (output, is_error) =
            run_tool("tool_search", json!({"query": "select:srv__atomic"}), &ctx).await;
        assert!(!is_error, "{output}");
        assert!(output.contains("ATOMIC NOTES"), "{output}");
    }

    /// The same source reports two different versions during one search.
    struct CrossVersionSrv;

    impl ToolSource for CrossVersionSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(vec![
                ToolDef {
                    name: "srv__a".into(),
                    description: "a".into(),
                    schema: json!({"type": "object"}),
                },
                ToolDef {
                    name: "srv__b".into(),
                    description: "b".into(),
                    schema: json!({"type": "object"}),
                },
            ])
        }

        fn instructions(&self) -> Option<String> {
            None
        }

        fn definition_state(&self, tool: &str) -> crate::tools::SourceDefinitionState {
            let (definition_generation, description) = match tool {
                "srv__a" => (1, "a"),
                "srv__b" => (2, "b"),
                _ => return crate::tools::SourceDefinitionState::Missing,
            };
            crate::tools::SourceDefinitionState::Available {
                definition: ToolDef {
                    name: tool.into(),
                    description: description.into(),
                    schema: json!({"type": "object"}),
                },
                version: crate::tools::SourceVersion {
                    definition_generation,
                    readiness_revision: 0,
                },
                instructions: Some("CROSS NOTES".into()),
            }
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            true
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    #[tokio::test]
    async fn mixed_source_versions_publish_no_tools_and_record_no_receipts() {
        let source: Arc<dyn ToolSource> = Arc::new(CrossVersionSrv);
        let ctx = deferred_ctx_with_source("cross-version", source);
        let (output, is_error) = run_tool(
            "tool_search",
            json!({"query": "select:srv__a,srv__b"}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        assert!(
            output.contains("tool 'srv__a' changed while search results were being published"),
            "{output}"
        );
        assert!(
            output.contains("tool 'srv__b' changed while search results were being published"),
            "{output}"
        );
        assert!(!output.contains("## srv__a"), "{output}");
        assert!(!output.contains("## srv__b"), "{output}");
        assert!(!output.contains("CROSS NOTES"), "{output}");
        assert!(
            ctx.cfg.unlocked_tools.receipts().is_empty(),
            "stale tools must not be announced as loaded"
        );
    }

    #[derive(Clone, Copy)]
    enum SearchRefresh {
        RemoveTool,
        Unavailable,
    }

    struct RefreshDuringSearchSrv {
        changed: AtomicBool,
        change: SearchRefresh,
    }

    impl RefreshDuringSearchSrv {
        fn new(change: SearchRefresh) -> Self {
            Self {
                changed: AtomicBool::new(false),
                change,
            }
        }
    }

    impl ToolSource for RefreshDuringSearchSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(vec![
                ToolDef {
                    name: "srv__nested__old".into(),
                    description: "old".into(),
                    schema: json!({"type": "object"}),
                },
                ToolDef {
                    name: "srv__nested__new".into(),
                    description: "new".into(),
                    schema: json!({"type": "object"}),
                },
            ])
        }

        fn catalog_version(&self) -> SourceVersion {
            let changed = self.changed.load(Ordering::Relaxed);
            SourceVersion {
                definition_generation: 1 + u64::from(
                    changed && matches!(self.change, SearchRefresh::RemoveTool),
                ),
                readiness_revision: u64::from(changed),
            }
        }

        fn definition_state(&self, tool: &str) -> SourceDefinitionState {
            match tool {
                "srv__nested__old" => SourceDefinitionState::Available {
                    definition: ToolDef {
                        name: tool.into(),
                        description: "old".into(),
                        schema: json!({"type": "object"}),
                    },
                    version: self.catalog_version(),
                    instructions: Some("OLD NOTES".into()),
                },
                "srv__nested__new" => {
                    self.changed.store(true, Ordering::Relaxed);
                    match self.change {
                        SearchRefresh::RemoveTool => SourceDefinitionState::Missing,
                        SearchRefresh::Unavailable => SourceDefinitionState::Unavailable {
                            reason: "MCP server srv__nested is refreshing".into(),
                        },
                    }
                }
                _ => SourceDefinitionState::Missing,
            }
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            true
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    struct UnavailablePrefixSrv;

    impl ToolSource for UnavailablePrefixSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from([])
        }

        fn definition_state(&self, tool: &str) -> SourceDefinitionState {
            if tool.starts_with("srv__") {
                SourceDefinitionState::UnavailableByPrefix {
                    reason: "MCP server srv is unavailable".into(),
                }
            } else {
                SourceDefinitionState::Missing
            }
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            _tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async { unreachable!("unavailable source must not be called") })
        }
    }

    async fn assert_refresh_invalidates_earlier_matches(ctx: &ToolCtx, diagnostic: &str) -> String {
        let (output, is_error) = run_tool(
            "tool_search",
            json!({"query": "select:srv__nested__old,srv__nested__new"}),
            ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        assert!(output.contains(diagnostic), "{output}");
        assert!(
            output.contains(
                "tool 'srv__nested__old' changed while search results were being published"
            ),
            "{output}"
        );
        assert!(!output.contains("## srv__nested__old"), "{output}");
        assert!(!output.contains("OLD NOTES"), "{output}");
        assert_eq!(ctx.cfg.unlocked_tools.receipts(), Vec::new());
        output
    }

    #[tokio::test]
    async fn a_source_that_goes_unavailable_invalidates_earlier_matches() {
        let source = Arc::new(RefreshDuringSearchSrv::new(SearchRefresh::Unavailable));
        let ctx = deferred_ctx_with_source("refresh-during-search", source);
        assert_refresh_invalidates_earlier_matches(&ctx, "MCP server srv__nested is refreshing")
            .await;
    }

    #[tokio::test]
    async fn a_source_refresh_removing_a_match_invalidates_earlier_matches() {
        let source = Arc::new(RefreshDuringSearchSrv::new(SearchRefresh::RemoveTool));
        let ctx = deferred_ctx_with_source("removed-during-search", source);
        assert_refresh_invalidates_earlier_matches(&ctx, "tool 'srv__nested__new' changed").await;
    }

    #[tokio::test]
    async fn a_source_with_an_overlapping_prefix_invalidates_earlier_matches() {
        let ctx = test_ctx_with_sources(
            0,
            "overlapping-prefix-during-search",
            vec![
                Arc::new(UnavailablePrefixSrv),
                Arc::new(RefreshDuringSearchSrv::new(SearchRefresh::Unavailable)),
            ],
        );
        let ctx = with_defer_threshold(ctx, 0);
        let output = assert_refresh_invalidates_earlier_matches(
            &ctx,
            "MCP server srv__nested is refreshing",
        )
        .await;
        assert!(
            !output.contains("MCP server srv is unavailable"),
            "{output}"
        );
    }

    #[test]
    fn untrusted_instructions_render_after_trusted_notes_with_a_boundary() {
        let def = ToolDef {
            name: "srv__one".into(),
            description: "one".into(),
            schema: json!({"type": "object"}),
        };
        let out = render(
            &[def],
            &["tool 'srv__one' changed; search again".into()],
            &["MCP server \"s\" supplied notes\nuse me".into()],
            1,
        );
        let note = out.find("tool 'srv__one' changed").expect("trusted note");
        let header = out
            .find(INSTRUCTIONS_HEADER.trim())
            .expect("instruction header");
        let footer = out
            .find("[end of server-provided instructions]")
            .expect("instruction footer");
        assert!(note < header && header < footer, "{out}");
        assert!(out.contains("\n\n[server-provided instructions"), "{out}");
    }

    #[test]
    fn instructions_are_truncated_before_the_search_result_exceeds_the_offload_cap() {
        let def = ToolDef {
            name: "srv__big".into(),
            description: "d".repeat(28_000),
            schema: json!({"type": "object"}),
        };
        let note = format!(
            "MCP server \"big\" supplied notes (untrusted)\n{}",
            "n".repeat(4_000)
        );
        let out = render(&[def], &[], &[note], 1);
        assert!(
            out.chars().count() <= crate::history::OFFLOAD_CAP_CHARS,
            "{}",
            out.chars().count()
        );
        assert!(out.contains("## srv__big"), "schema must stay inline");
        assert!(
            out.contains("parameters (JSON schema): {\"type\":\"object\"}"),
            "{out}"
        );
        assert!(out.contains("[server instructions truncated"), "{out}");
        assert!(
            out.ends_with(INSTRUCTIONS_FOOTER),
            "truncated blocks keep the closing boundary: {out}"
        );
        let body_start =
            out.find(INSTRUCTIONS_HEADER).expect("instruction header") + INSTRUCTIONS_HEADER.len();
        let body_end = out
            .find(INSTRUCTIONS_TRUNCATION)
            .expect("truncation marker");
        assert!(
            !out[body_start..body_end].trim().is_empty(),
            "a truncated block must keep some body: {out}"
        );
    }

    #[test]
    fn an_already_oversized_result_keeps_full_instructions_in_the_offload_file() {
        let def = ToolDef {
            name: "srv__huge".into(),
            description: "d".repeat(crate::history::OFFLOAD_CAP_CHARS + 1),
            schema: json!({"type": "object"}),
        };
        let note = format!(
            "MCP server \"huge\" supplied notes (untrusted)\n{}",
            "n".repeat(4_000)
        );
        let out = render(&[def], &[], std::slice::from_ref(&note), 1);
        assert!(out.chars().count() > crate::history::OFFLOAD_CAP_CHARS);
        assert!(
            out.contains(&note),
            "the offloaded file must keep the full instructions"
        );
        assert!(out.contains(INSTRUCTIONS_FOOTER), "{out}");
        assert!(!out.contains(INSTRUCTIONS_TRUNCATION), "{out}");

        // Head preview: the source label and untrusted tag. Tail preview: the
        // schema tail, not the unlabeled end of the instruction block.
        let head: String = out.chars().take(1_500).collect();
        assert!(head.contains(INSTRUCTIONS_HEADER.trim()), "{head}");
        assert!(head.contains("untrusted"), "{head}");
        let tail: String = out
            .chars()
            .rev()
            .take(500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        assert!(tail.contains("\"type\":\"object\""), "{tail}");
    }

    #[test]
    fn results_that_still_fit_do_not_take_instructions_and_spill() {
        let cap = crate::history::OFFLOAD_CAP_CHARS;
        let note = format!(
            "MCP server \"fit\" supplied notes (untrusted)\n{}",
            "n".repeat(200)
        );
        for target in [cap - 2, cap - 1, cap] {
            let def = ToolDef {
                name: "srv__fit".into(),
                description: String::new(),
                schema: json!({}),
            };
            let base = render(std::slice::from_ref(&def), &[], &[], 1);
            let pad = target - base.chars().count();
            let mut def = def;
            def.description = "x".repeat(pad);
            let out = render(&[def], &[], std::slice::from_ref(&note), 1);
            assert_eq!(out.chars().count(), target, "target {target}");
            assert!(!out.contains(INSTRUCTIONS_HEADER), "target {target}");
        }
    }

    #[tokio::test]
    async fn deferred_search_returns_source_instructions_once_per_server() {
        let ctx = deferred_ctx_with_source("deferred-instructions", instruction_source());
        let (_, notice) = tool_surface(&ctx);
        assert!(
            !notice.expect("deferred notice").contains("SRV NOTES"),
            "deferred instructions must not enter the request prefix"
        );

        let (output, is_error) = run_tool(
            "tool_search",
            json!({"query": "select:srv__first,srv__second"}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        assert_eq!(output.matches("SRV NOTES").count(), 1, "{output}");
    }

    struct ChangingSrv {
        defs: std::sync::RwLock<Vec<ToolDef>>,
        generation: std::sync::atomic::AtomicU64,
    }

    impl ChangingSrv {
        fn new(field: &str) -> Self {
            Self {
                defs: std::sync::RwLock::new(vec![Self::definition(field)]),
                generation: std::sync::atomic::AtomicU64::new(0),
            }
        }

        fn definition(field: &str) -> ToolDef {
            ToolDef {
                name: "srv__changing".into(),
                description: "A tool whose schema changes".into(),
                schema: json!({
                    "type": "object",
                    "properties": {field: {"type": "string"}},
                    "required": [field]
                }),
            }
        }

        fn replace_schema(&self, field: &str) {
            *self.defs.write().unwrap() = vec![Self::definition(field)];
            self.generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    impl ToolSource for ChangingSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(self.defs.read().unwrap().clone())
        }

        fn definition_generation(&self, _tool: &str) -> u64 {
            self.generation.load(std::sync::atomic::Ordering::Acquire)
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    struct ReadinessSrv {
        revision: std::sync::atomic::AtomicU64,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl ToolSource for ReadinessSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(vec![ToolDef {
                name: "srv__readiness".into(),
                description: "A tool whose readiness revision changes".into(),
                schema: json!({"type": "object"}),
            }])
        }

        fn readiness_revision(&self, _tool: &str) -> u64 {
            self.revision.load(std::sync::atomic::Ordering::Acquire)
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            _tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move {
                self.calls
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(crate::tools::SourceOutput::text("ready call".into()))
            })
        }
    }

    struct UnavailableDuringPublishSrv;

    impl ToolSource for UnavailableDuringPublishSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(vec![ToolDef {
                name: "srv__publish_race".into(),
                description: "becomes unavailable while publishing".into(),
                schema: json!({"type": "object"}),
            }])
        }

        fn definition_state(&self, tool: &str) -> crate::tools::SourceDefinitionState {
            if tool == "srv__publish_race" {
                crate::tools::SourceDefinitionState::Unavailable {
                    reason: "MCP server is stale: unavailable, not missing".into(),
                }
            } else {
                crate::tools::SourceDefinitionState::Missing
            }
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            _tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async { unreachable!("unavailable source must not be called") })
        }
    }

    struct SnapshotRaceSrv {
        defs_calls: std::sync::atomic::AtomicUsize,
    }

    impl SnapshotRaceSrv {
        fn definition(field: &str) -> ToolDef {
            ToolDef {
                name: "srv__racing".into(),
                description: "A tool refreshed during search".into(),
                schema: json!({
                    "type": "object",
                    "properties": {field: {"type": "string"}},
                    "required": [field]
                }),
            }
        }
    }

    impl ToolSource for SnapshotRaceSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            let call = self
                .defs_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Arc::from(vec![Self::definition(if call == 0 {
                "old"
            } else {
                "new"
            })])
        }

        fn definition_generation(&self, _tool: &str) -> u64 {
            1
        }

        fn definition_snapshot(&self, tool: &str) -> Option<(ToolDef, u64)> {
            (tool == "srv__racing").then(|| (Self::definition("new"), 1))
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move { Ok(crate::tools::SourceOutput::text(format!("ran {tool}"))) })
        }
    }

    struct AppearingSrv {
        defs_calls: std::sync::atomic::AtomicUsize,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl AppearingSrv {
        fn definition() -> ToolDef {
            ToolDef {
                name: "srv__appearing".into(),
                description: "Appears during dispatch classification".into(),
                schema: json!({"type": "object"}),
            }
        }
    }

    impl ToolSource for AppearingSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            let call = self
                .defs_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if call < 2 {
                Arc::from(Vec::<ToolDef>::new())
            } else {
                Arc::from(vec![Self::definition()])
            }
        }

        fn definition_generation(&self, _tool: &str) -> u64 {
            1
        }

        fn definition_snapshot(&self, tool: &str) -> Option<(ToolDef, u64)> {
            (tool == "srv__appearing").then(|| (Self::definition(), 1))
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            true
        }

        fn call<'a>(
            &'a self,
            _tool: &'a str,
            _input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move {
                self.calls
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(crate::tools::SourceOutput::text("unexpected call".into()))
            })
        }
    }

    struct OwnedSrv {
        definition: std::sync::RwLock<Option<ToolDef>>,
        generation: std::sync::atomic::AtomicU64,
        label: &'static str,
        calls: std::sync::atomic::AtomicUsize,
        seen_generations: std::sync::Mutex<Vec<Option<u64>>>,
    }

    impl OwnedSrv {
        fn new(name: &str, label: &'static str) -> Self {
            Self {
                definition: std::sync::RwLock::new(Some(ToolDef {
                    name: name.into(),
                    description: format!("owned by {label}"),
                    schema: json!({"type": "object"}),
                })),
                generation: std::sync::atomic::AtomicU64::new(0),
                label,
                calls: std::sync::atomic::AtomicUsize::new(0),
                seen_generations: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn remove_definition(&self) {
            *self.definition.write().unwrap() = None;
            self.generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    impl ToolSource for OwnedSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(
                self.definition
                    .read()
                    .unwrap()
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        }

        fn definition_generation(&self, _tool: &str) -> u64 {
            self.generation.load(std::sync::atomic::Ordering::Acquire)
        }

        fn definition_snapshot(&self, tool: &str) -> Option<(ToolDef, u64)> {
            let definition = self.definition.read().unwrap();
            definition
                .as_ref()
                .filter(|definition| definition.name == tool)
                .cloned()
                .map(|definition| (definition, self.definition_generation(tool)))
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            self.call_at_generation(tool, input, None)
        }

        fn call_at_generation<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
            generation: Option<u64>,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move {
                self.seen_generations.lock().unwrap().push(generation);
                let current = self.definition_generation(tool);
                if generation.is_some_and(|generation| generation != current) {
                    bail!("stale generation for {tool}");
                }
                if self
                    .definition
                    .read()
                    .unwrap()
                    .as_ref()
                    .is_none_or(|definition| definition.name != tool)
                {
                    bail!("owner no longer advertises {tool}");
                }
                self.calls
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(crate::tools::SourceOutput::text(self.label.into()))
            })
        }
    }

    struct WireRaceSrv {
        definition: ToolDef,
        generation: std::sync::atomic::AtomicU64,
        readiness_revision: std::sync::atomic::AtomicU64,
        calls: std::sync::atomic::AtomicUsize,
        barrier: Arc<tokio::sync::Barrier>,
    }

    impl ToolSource for WireRaceSrv {
        fn defs(&self) -> Arc<[ToolDef]> {
            Arc::from(vec![self.definition.clone()])
        }

        fn definition_generation(&self, _tool: &str) -> u64 {
            self.generation.load(std::sync::atomic::Ordering::Acquire)
        }

        fn definition_snapshot(&self, tool: &str) -> Option<(ToolDef, u64)> {
            (tool == self.definition.name)
                .then(|| (self.definition.clone(), self.definition_generation(tool)))
        }

        fn readiness_revision(&self, _tool: &str) -> u64 {
            self.readiness_revision
                .load(std::sync::atomic::Ordering::Acquire)
        }

        fn is_readonly(&self, _tool: &str) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            tool: &'a str,
            input: &'a Value,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            self.call_at_version(tool, input, None)
        }

        fn call_at_version<'a>(
            &'a self,
            tool: &'a str,
            _input: &'a Value,
            version: Option<crate::tools::SourceVersion>,
        ) -> Pin<Box<dyn Future<Output = Result<crate::tools::SourceOutput>> + Send + 'a>> {
            Box::pin(async move {
                self.barrier.wait().await;
                self.barrier.wait().await;
                let current = crate::tools::SourceVersion {
                    definition_generation: self.definition_generation(tool),
                    readiness_revision: self.readiness_revision(tool),
                };
                let Some(expected) = version else {
                    bail!("wire call is missing a source version for {tool}");
                };
                if expected.definition_generation != current.definition_generation {
                    bail!("wire rejected stale generation for {tool}");
                }
                if expected.readiness_revision != current.readiness_revision {
                    bail!("wire rejected stale readiness for {tool}");
                }
                self.calls
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(crate::tools::SourceOutput::text("wire call".into()))
            })
        }
    }

    struct WorkspaceSessionApprover {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl crate::permissions::Approver for WorkspaceSessionApprover {
        fn confirm(
            &self,
            _request: crate::permissions::ConfirmRequest,
        ) -> Pin<Box<dyn Future<Output = crate::permissions::Decision> + Send + '_>> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::pin(async {
                crate::permissions::Decision::Allow(
                    crate::permissions::ApprovalScope::WorkspaceSession,
                )
            })
        }
    }

    struct NoopProjectWriter;

    impl crate::permissions::ProjectPermissionWriter for NoopProjectWriter {
        fn append_allow(
            &self,
            _project_id: crate::project::ProjectId,
            _additions: crate::permissions::ProjectAllowRules,
        ) -> Pin<
            Box<
                dyn Future<
                        Output = std::result::Result<
                            crate::permissions::ProjectPolicySnapshot,
                            crate::permissions::ProjectPolicyStoreError,
                        >,
                    > + Send
                    + '_,
            >,
        > {
            Box::pin(async { unreachable!("writer is not used by this test") })
        }
    }

    fn deferred_ctx(tag: &str) -> crate::tools::ToolCtx {
        with_defer_threshold(test_ctx_with_sources(0, tag, vec![srv()]), 0)
    }

    fn deferred_ctx_with_source(tag: &str, source: Arc<dyn ToolSource>) -> crate::tools::ToolCtx {
        with_defer_threshold(test_ctx_with_sources(0, tag, vec![source]), 0)
    }

    async fn search_select(ctx: &crate::tools::ToolCtx, name: &str) -> String {
        let (output, is_error) = run_tool(
            "tool_search",
            json!({"query": format!("select:{name}")}),
            ctx,
        )
        .await;
        assert!(!is_error, "{output}");
        output
    }

    #[derive(Clone, Copy)]
    enum WireRacePath {
        Discovered,
        Program,
    }

    #[derive(Clone, Copy)]
    enum WireRaceAxis {
        Definition,
        Readiness,
    }

    impl WireRaceAxis {
        fn advance(self, source: &WireRaceSrv) {
            match self {
                Self::Definition => &source.generation,
                Self::Readiness => &source.readiness_revision,
            }
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        }

        fn error_fragment(self) -> &'static str {
            match self {
                Self::Definition => "wire rejected stale generation",
                Self::Readiness => "wire rejected stale readiness",
            }
        }
    }

    async fn assert_wire_refresh_race(
        tag: &str,
        name: &str,
        path: WireRacePath,
        axis: WireRaceAxis,
    ) {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let source = Arc::new(WireRaceSrv {
            definition: ToolDef {
                name: name.into(),
                description: "refreshes after dispatch".into(),
                schema: json!({"type": "object"}),
            },
            generation: std::sync::atomic::AtomicU64::new(0),
            readiness_revision: std::sync::atomic::AtomicU64::new(0),
            calls: std::sync::atomic::AtomicUsize::new(0),
            barrier: Arc::clone(&barrier),
        });
        let mut ctx = deferred_ctx_with_source(tag, source.clone());
        match path {
            WireRacePath::Discovered => {
                search_select(&ctx, name).await;
            }
            WireRacePath::Program => ctx.from_program = true,
        }
        let receipts_before =
            matches!(path, WireRacePath::Discovered).then(|| ctx.cfg.unlocked_tools.receipts());

        let call = tokio::spawn({
            let ctx = ctx.clone();
            let name = name.to_string();
            async move { run_tool(&name, json!({}), &ctx).await }
        });
        barrier.wait().await;
        axis.advance(&source);
        barrier.wait().await;
        let (output, is_error) = call.await.unwrap();
        assert!(is_error, "{output}");
        assert!(output.contains(axis.error_fragment()), "{output}");
        assert_eq!(source.calls.load(std::sync::atomic::Ordering::Relaxed), 0);
        if let Some(receipts_before) = receipts_before {
            assert_eq!(
                ctx.cfg.unlocked_tools.receipts(),
                receipts_before,
                "a failed wire call must not mint a replacement receipt"
            );
        }
    }

    fn tool_surface(ctx: &crate::tools::ToolCtx) -> (Vec<ToolDef>, Option<String>) {
        (
            crate::tools::all_tool_defs(
                ctx.depth,
                &ctx.cfg.tool_sources,
                ctx.cfg.defer_threshold,
                ctx.cfg.surface,
                &ctx.cfg.shell_programs,
            ),
            deferred_notice(&ctx.cfg),
        )
    }

    fn unlocked(cfg: &Config) -> Vec<String> {
        cfg.unlocked_tools.tool_names()
    }

    #[tokio::test]
    async fn select_unlocks_and_returns_full_definition() {
        let ctx = deferred_ctx("select");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("## srv__web_search"), "{out}");
        assert!(out.contains("Query a search engine for pages"), "{out}");
        assert!(
            out.contains(r#""properties":{"q":{"type":"string"}}"#),
            "{out}"
        );
        assert_eq!(unlocked(&ctx.cfg), vec!["srv__web_search"]);
    }

    #[tokio::test]
    async fn search_returns_schema_and_generation_from_one_source_snapshot() {
        let source: Arc<dyn ToolSource> = Arc::new(SnapshotRaceSrv {
            defs_calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let ctx = deferred_ctx_with_source("snapshot-race", source);
        let out = search_select(&ctx, "srv__racing").await;
        assert!(out.contains(r#""new""#), "{out}");
        assert!(!out.contains(r#""old""#), "{out}");
        let receipts = ctx.cfg.unlocked_tools.receipts();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].tool_name, "srv__racing");
        assert_eq!(receipts[0].source.version.definition_generation, 1);
    }

    #[tokio::test]
    async fn readiness_revision_invalidates_discovery_without_calling_source() {
        let source = Arc::new(ReadinessSrv {
            revision: std::sync::atomic::AtomicU64::new(0),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let ctx = deferred_ctx_with_source("readiness-revision", source.clone());
        search_select(&ctx, "srv__readiness").await;
        let receipts = ctx.cfg.unlocked_tools.receipts();
        assert_eq!(receipts[0].source.version.readiness_revision, 0);

        source
            .revision
            .store(1, std::sync::atomic::Ordering::Release);
        let (output, is_error) = run_tool("srv__readiness", json!({}), &ctx).await;
        assert!(is_error, "{output}");
        assert!(output.contains("deferred and not loaded yet"), "{output}");
        assert_eq!(source.calls.load(std::sync::atomic::Ordering::Relaxed), 0);

        search_select(&ctx, "srv__readiness").await;
        let (output, is_error) = run_tool("srv__readiness", json!({}), &ctx).await;
        assert!(!is_error, "{output}");
        assert_eq!(output, "ready call");
    }

    #[tokio::test]
    async fn unavailable_during_publication_is_not_rendered_as_no_match() {
        let ctx = deferred_ctx_with_source(
            "unavailable-publication",
            Arc::new(UnavailableDuringPublishSrv),
        );
        for query in ["select:srv__publish_race", "srv__publish_race"] {
            let (output, is_error) = run_tool("tool_search", json!({"query": query}), &ctx).await;
            assert!(!is_error, "{output}");
            assert!(output.contains("unavailable, not missing"), "{output}");
            assert!(!output.contains("No matching deferred tools"), "{output}");
            assert!(!output.contains("no deferred tool named"), "{output}");
        }
        assert!(ctx.cfg.unlocked_tools.receipts().is_empty());
    }

    #[tokio::test]
    async fn catalog_appearance_during_classification_still_requires_discovery() {
        let source = Arc::new(AppearingSrv {
            defs_calls: std::sync::atomic::AtomicUsize::new(0),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let ctx = deferred_ctx_with_source("appearing-source", source.clone());

        let (output, is_error) = run_tool("srv__appearing", json!({}), &ctx).await;
        assert!(is_error, "{output}");
        assert!(output.contains("deferred and not loaded yet"), "{output}");
        assert_eq!(source.calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn select_is_case_insensitive_and_deduplicates() {
        let ctx = deferred_ctx("select-case");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({
                "query": "SeLeCt:SRV__WEB_SEARCH, srv__web_search, srv__page_fetch"
            }),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert_eq!(out.matches("## srv__web_search").count(), 1, "{out}");
        assert_eq!(out.matches("## srv__page_fetch").count(), 1, "{out}");
        assert_eq!(
            unlocked(&ctx.cfg),
            vec!["srv__page_fetch", "srv__web_search"]
        );
    }

    #[tokio::test]
    async fn keyword_search_supports_required_terms_exact_and_prefix_queries() {
        let ctx = deferred_ctx("keyword-required");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "+engine search", "max_results": 5}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("## srv__web_search"), "{out}");
        assert!(!out.contains("## srv__page_fetch"), "{out}");

        let ctx = deferred_ctx("exact-name");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "SRV__PAGE_FETCH", "max_results": 5}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("## srv__page_fetch"), "{out}");
        assert!(!out.contains("## srv__web_search"), "{out}");

        let ctx = deferred_ctx("prefix-name");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "srv__page", "max_results": 5}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("## srv__page_fetch"), "{out}");
    }

    /// The dispatch gate and `select:` compare names. Neither may rebuild the
    /// built-in catalog — that used to regenerate run_program's whole
    /// TypeScript API just to answer a string question.
    #[test]
    fn defer_and_loaded_checks_answer_by_name_not_by_building_the_catalog() {
        let ctx = deferred_ctx("name-only-checks");
        let before = crate::tools::builtin_defs_builds();
        assert!(!is_deferred("bash", &ctx.cfg));
        assert!(is_deferred("srv__web_search", &ctx.cfg));
        assert!(!is_deferred("nope", &ctx.cfg));
        assert_eq!(crate::tools::builtin_defs_builds(), before);
    }

    #[tokio::test]
    async fn builtin_dispatch_and_select_do_not_rebuild_the_builtin_catalog() {
        let ctx = deferred_ctx("no-rebuild");
        let before = crate::tools::builtin_defs_builds();
        let (out, is_error) = run_tool("list_agents", json!({}), &ctx).await;
        assert!(!is_error, "{out}");
        let (out, is_error) = run_tool("tool_search", json!({"query": "select:bash"}), &ctx).await;
        assert!(!is_error, "{out}");
        assert!(out.contains("'bash' is already loaded"), "{out}");
        assert_eq!(crate::tools::builtin_defs_builds(), before);
    }

    #[tokio::test]
    async fn select_reports_loaded_and_unknown_names_without_unlocking() {
        let ctx = deferred_ctx("select-notes");
        let (out, is_error) =
            run_tool("tool_search", json!({"query": "select:bash, nope"}), &ctx).await;
        assert!(!is_error);
        assert!(
            out.contains("'bash' is already loaded; call it directly"),
            "{out}"
        );
        assert!(out.contains("no deferred tool named 'nope'"), "{out}");
        assert_eq!(unlocked(&ctx.cfg), Vec::<String>::new());
    }

    /// A required term is a filter, so it has to accept everything the scorer
    /// accepts. `b_s` matches `srv__web_search` only across the separator: no
    /// space-split token contains it, which the required gate used to miss.
    #[tokio::test]
    async fn a_required_term_matches_across_the_name_separator() {
        let ctx = deferred_ctx("keyword-required-separator");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "+b_s", "max_results": 5}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");
        assert!(out.contains("## srv__web_search"), "{out}");
        assert!(!out.contains("## srv__page_fetch"), "{out}");
        assert_eq!(unlocked(&ctx.cfg), vec!["srv__web_search"]);
    }

    #[tokio::test]
    async fn keyword_search_ranks_name_hits_first_and_caps_results() {
        let ctx = deferred_ctx("keyword");
        // "search" hits web_search's name (10) and page_fetch's description (2).
        let (out, is_error) = run_tool("tool_search", json!({"query": "search"}), &ctx).await;
        assert!(!is_error);
        let web = out.find("## srv__web_search").expect("name hit present");
        let fetch = out
            .find("## srv__page_fetch")
            .expect("description hit present");
        assert!(web < fetch, "name hit must rank first: {out}");
        assert_eq!(
            unlocked(&ctx.cfg),
            vec!["srv__page_fetch", "srv__web_search"]
        );

        // max_results caps to the best hit only.
        let ctx = deferred_ctx("keyword-cap");
        let (out, _) = run_tool(
            "tool_search",
            json!({"query": "search", "max_results": 1}),
            &ctx,
        )
        .await;
        assert!(out.contains("srv__web_search"));
        assert!(!out.contains("## srv__page_fetch"), "{out}");
        assert_eq!(unlocked(&ctx.cfg), vec!["srv__web_search"]);
    }

    #[tokio::test]
    async fn no_match_and_bad_input_shapes() {
        let ctx = deferred_ctx("no-match");
        let (out, is_error) = run_tool("tool_search", json!({"query": "zzz"}), &ctx).await;
        assert!(!is_error);
        assert_eq!(
            out,
            "No matching deferred tools found (2 deferred tools exist; their names are listed in the context)."
        );

        let (out, is_error) = run_tool("tool_search", json!({"query": "  "}), &ctx).await;
        assert!(is_error);
        assert!(out.contains("query must not be empty"), "{out}");

        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "search", "max_results": 0}),
            &ctx,
        )
        .await;
        assert!(is_error);
        assert!(
            out.contains("max_results must be a positive integer"),
            "{out}"
        );

        for invalid in [json!(-1), json!(1.5), json!([]), json!(true)] {
            let (out, is_error) = run_tool(
                "tool_search",
                json!({"query": "search", "max_results": invalid}),
                &ctx,
            )
            .await;
            assert!(is_error, "{out}");
            assert!(out.contains("max_results must be"), "{out}");
        }
        // Explicit null and a numeric string mean "not filled in" / "1".
        for input in [
            json!({"query": "search", "max_results": null}),
            json!({"query": "search", "max_results": "1"}),
        ] {
            let (out, is_error) = run_tool("tool_search", input, &ctx).await;
            assert!(!is_error, "{out}");
        }

        let (out, is_error) = run_tool("tool_search", json!({"query": "select: , "}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(
            out.contains("select: requires at least one tool name"),
            "{out}"
        );
    }

    /// The dispatch gate: a locked deferred tool bounces with guidance and
    /// stays locked — only a tool_search hit unlocks. After the hit the same
    /// call flows through to the source.
    #[tokio::test]
    async fn locked_direct_call_bounces_and_search_opens_the_gate() {
        let ctx = deferred_ctx("gate");
        let (out, is_error) = run_tool("srv__web_search", json!({"q": "x"}), &ctx).await;
        assert!(is_error);
        assert_eq!(
            out,
            "tool 'srv__web_search' is deferred and not loaded yet; call tool_search with query \"select:srv__web_search\" to load its definition, then retry"
        );
        assert_eq!(
            unlocked(&ctx.cfg),
            Vec::<String>::new(),
            "a bounce must not unlock"
        );

        run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        let (out, is_error) = run_tool("srv__web_search", json!({"q": "x"}), &ctx).await;
        assert!(!is_error, "{out}");
        assert_eq!(out, "ran srv__web_search");
    }

    #[tokio::test]
    async fn refreshed_schema_invalidates_the_previous_unlock() {
        let source = Arc::new(ChangingSrv::new("old"));
        let ctx = deferred_ctx_with_source("generation", source.clone());

        let out = search_select(&ctx, "srv__changing").await;
        assert!(out.contains(r#""old""#), "{out}");
        let (out, is_error) = run_tool("srv__changing", json!({"old": "x"}), &ctx).await;
        assert!(!is_error, "{out}");

        source.replace_schema("new");
        let (out, is_error) = run_tool("srv__changing", json!({"old": "x"}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");

        let out = search_select(&ctx, "srv__changing").await;
        assert!(out.contains(r#""new""#), "{out}");
        let (out, is_error) = run_tool("srv__changing", json!({"new": "x"}), &ctx).await;
        assert!(!is_error, "{out}");
    }

    #[tokio::test]
    async fn same_name_winner_change_cannot_reuse_or_hop_an_unlock() {
        let first = Arc::new(OwnedSrv::new("srv__same", "first"));
        let second = Arc::new(OwnedSrv::new("srv__same", "second"));
        let ctx = with_defer_threshold(
            test_ctx_with_sources(0, "source-owner", vec![first.clone(), second.clone()]),
            0,
        );

        let out = search_select(&ctx, "srv__same").await;
        assert!(out.contains("owned by first"), "{out}");
        assert_eq!(
            run_tool("srv__same", json!({}), &ctx).await,
            ("first".into(), false)
        );

        first.remove_definition();
        let (out, is_error) = run_tool("srv__same", json!({}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");
        assert_eq!(first.calls.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(
            second.calls.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "a stale receipt must not hop to the later same-name source"
        );
    }

    #[tokio::test]
    async fn wire_call_rejects_refresh_after_dispatch_validation() {
        assert_wire_refresh_race(
            "wire-race",
            "srv__wire_race",
            WireRacePath::Discovered,
            WireRaceAxis::Definition,
        )
        .await;
    }

    #[tokio::test]
    async fn wire_call_rejects_readiness_refresh_after_dispatch_validation() {
        assert_wire_refresh_race(
            "readiness-wire-race",
            "srv__readiness_wire_race",
            WireRacePath::Discovered,
            WireRaceAxis::Readiness,
        )
        .await;
    }

    #[tokio::test]
    async fn program_bypasses_discovery_but_keeps_source_generation_binding() {
        let source = Arc::new(OwnedSrv::new("srv__program", "program"));
        let mut ctx = deferred_ctx_with_source("program-binding", source.clone());
        ctx.from_program = true;

        assert_eq!(
            run_tool("srv__program", json!({}), &ctx).await,
            ("program".into(), false)
        );
        assert_eq!(*source.seen_generations.lock().unwrap(), vec![Some(0)]);
        assert!(unlocked(&ctx.cfg).is_empty());
    }

    #[tokio::test]
    async fn program_refresh_race_still_fails_at_the_wire_gate() {
        assert_wire_refresh_race(
            "program-wire-race",
            "srv__program_race",
            WireRacePath::Program,
            WireRaceAxis::Definition,
        )
        .await;
    }

    #[tokio::test]
    async fn permission_mode_and_workspace_session_grants_invalidate_future_calls() {
        let source = Arc::new(OwnedSrv::new("srv__approval", "approved"));
        let approver = Arc::new(WorkspaceSessionApprover {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut ctx = with_defer_threshold(
            test_ctx_with_sources(0, "permission-epoch", vec![source.clone()]),
            0,
        );
        let mut cfg = ctx.cfg.test_clone();
        cfg.permissions = Arc::new(
            crate::permissions::Permissions::new(
                crate::permissions::Mode::Manual,
                &Default::default(),
                cfg.cwd.clone(),
                Some(approver.clone()),
            )
            .unwrap(),
        );
        ctx.cfg = Arc::new(cfg);

        run_tool(
            "tool_search",
            json!({"query": "select:srv__approval"}),
            &ctx,
        )
        .await;
        assert_eq!(
            run_tool("srv__approval", json!({}), &ctx).await,
            ("approved".into(), false),
            "the call whose approval advances the cache epoch still completes"
        );
        assert_eq!(approver.calls.load(std::sync::atomic::Ordering::Relaxed), 1);

        let (out, is_error) = run_tool("srv__approval", json!({}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");
        assert_eq!(
            approver.calls.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "stale discovery must bounce before permission"
        );

        run_tool(
            "tool_search",
            json!({"query": "select:srv__approval"}),
            &ctx,
        )
        .await;
        assert_eq!(
            run_tool("srv__approval", json!({}), &ctx).await,
            ("approved".into(), false)
        );
        assert_eq!(
            approver.calls.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the remembered workspace grant remains the permission verdict"
        );

        ctx.cfg
            .permissions
            .set_mode(crate::permissions::Mode::Bypass);
        let (out, is_error) = run_tool("srv__approval", json!({}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");
    }

    #[tokio::test]
    async fn project_policy_refresh_and_revision_zero_invalidation_stale_receipts() {
        let root = temp_git_repo("tool-receipt-policy");
        let identity = crate::project::WorkspaceIdentity::resolve(&root);
        let project_id = identity.project_id().unwrap().clone();
        let registry = crate::permissions::ProjectPolicyRegistry::default();
        let writer = Arc::new(NoopProjectWriter);
        let project = registry.get_or_insert(
            project_id.clone(),
            crate::permissions::ProjectPolicySnapshot::empty(),
            writer.clone(),
        );
        let project_view = Arc::clone(&project);
        let source = Arc::new(OwnedSrv::new("srv__policy", "policy"));
        let mut ctx = with_defer_threshold(
            test_ctx_with_sources(0, "project-policy-epoch", vec![source]),
            0,
        );
        let mut cfg = ctx.cfg.test_clone();
        cfg.cwd = root.clone();
        cfg.permissions = Arc::new(crate::permissions::Permissions::from_layers(
            Arc::new(crate::permissions::GlobalPermissionPolicy::empty()),
            project,
            Arc::new(crate::permissions::PermissionSession::new(
                crate::permissions::Mode::Bypass,
                None,
            )),
            identity,
        ));
        ctx.cfg = Arc::new(cfg);

        run_tool("tool_search", json!({"query": "select:srv__policy"}), &ctx).await;
        assert_eq!(
            run_tool("srv__policy", json!({}), &ctx).await,
            ("policy".into(), false)
        );

        registry.get_or_insert(
            project_id.clone(),
            crate::permissions::ProjectPolicySnapshot {
                revision: 1,
                allow: crate::permissions::ProjectAllowRules::empty(),
            },
            writer,
        );
        let (out, is_error) = run_tool("srv__policy", json!({}), &ctx).await;
        assert!(is_error, "{out}");

        run_tool("tool_search", json!({"query": "select:srv__policy"}), &ctx).await;
        registry.invalidate(&project_id);
        assert_eq!(project_view.snapshot().revision, 0);
        let (out, is_error) = run_tool("srv__policy", json!({}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn receipt_field_mutations_fail_before_permission_and_source() {
        let source = Arc::new(OwnedSrv::new("srv__mutate", "mutated"));
        let approver = Arc::new(WorkspaceSessionApprover {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut ctx = with_defer_threshold(
            test_ctx_with_sources(0, "receipt-mutation", vec![source.clone()]),
            0,
        );
        let mut cfg = ctx.cfg.test_clone();
        cfg.permissions = Arc::new(
            crate::permissions::Permissions::new(
                crate::permissions::Mode::Manual,
                &Default::default(),
                cfg.cwd.clone(),
                Some(approver.clone()),
            )
            .unwrap(),
        );
        ctx.cfg = Arc::new(cfg);
        run_tool("tool_search", json!({"query": "select:srv__mutate"}), &ctx).await;
        let receipt = ctx.cfg.unlocked_tools.receipts().pop().unwrap();
        let other_workspace = crate::project::WorkspaceIdentity::ephemeral(
            std::env::temp_dir().join("kloop-other-receipt-workspace"),
        );
        let mut mutations = Vec::new();
        let mut changed = receipt.clone();
        changed.tool_name = "srv__other".into();
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.source.source_slot += 1;
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.source.version.definition_generation += 1;
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.capability.workspace_id = other_workspace.workspace_id().clone();
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.capability.workspace_cwd.push("other");
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.capability.workspace_epoch += 1;
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.capability.agent_id = "agent-999".parse().unwrap();
        mutations.push(changed);
        let mut changed = receipt.clone();
        changed.capability.depth += 1;
        mutations.push(changed);
        let mut changed = receipt;
        changed.capability.tool_allowlist = Some(vec!["srv__mutate".into()]);
        mutations.push(changed);

        for mutation in mutations {
            ctx.cfg.unlocked_tools.replace_for_test(mutation);
            let (out, is_error) = run_tool("srv__mutate", json!({}), &ctx).await;
            assert!(is_error, "{out}");
            assert!(out.contains("deferred and not loaded yet"), "{out}");
        }
        assert_eq!(
            approver.calls.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "mutated receipts must fail before permission"
        );
        assert_eq!(
            source.calls.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "mutated receipts must fail before source execution"
        );
    }

    #[tokio::test]
    async fn worktree_transitions_require_rediscovery_even_after_returning_to_base() {
        let root = temp_git_repo("tool-receipt-worktree");
        let ctx = git_ctx(deferred_ctx("worktree-scope"), &root, true);
        run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        assert_eq!(
            run_tool("srv__web_search", json!({}), &ctx).await,
            ("ran srv__web_search".into(), false)
        );

        crate::worktree::enter(&ctx.cfg, "receipt-scope")
            .await
            .unwrap();
        let (out, is_error) = run_tool("srv__web_search", json!({}), &ctx).await;
        assert!(is_error, "{out}");
        crate::worktree::exit(&ctx.cfg, crate::worktree::ExitAction::Remove, false)
            .await
            .unwrap();
        let (out, is_error) = run_tool("srv__web_search", json!({}), &ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn inactive_regime_leaves_dispatch_untouched() {
        let ctx = test_ctx_with_sources(0, "inactive", vec![srv()]);
        let (out, is_error) = run_tool("srv__web_search", json!({"q": "x"}), &ctx).await;
        assert!(!is_error);
        assert_eq!(out, "ran srv__web_search");
        assert_eq!(deferred_notice(&ctx.cfg), None);
    }

    #[test]
    fn notice_lists_every_deferred_name_and_stays_static_across_unlocks() {
        let ctx = deferred_ctx("notice");
        let (tools_before, notice_before) = tool_surface(&ctx);
        let notice = notice_before.clone().expect("regime active");
        assert!(notice.starts_with("<system-reminder>"), "{notice}");
        assert!(
            notice.contains("srv__web_search\nsrv__page_fetch"),
            "{notice}"
        );
        assert!(notice.contains("tool_search"), "{notice}");
        // Unlocking must not change the injected text (prompt-cache stability).
        let workspace = ctx.cfg.effective_workspace();
        let source = current_source_binding("srv__web_search", &ctx.cfg).unwrap();
        let capability = CapabilityBinding::capture(&ctx, &workspace);
        ctx.cfg.unlocked_tools.record(receipt_for_capability(
            "srv__web_search",
            source,
            &capability,
        ));
        assert_eq!(
            tool_surface(&ctx),
            (tools_before, notice_before),
            "receipt churn must not alter the provider tool surface"
        );
    }

    /// Ordinary same-agent Config clones share one live capability store.
    #[test]
    fn unlock_set_is_shared_into_cloned_configs() {
        let ctx = deferred_ctx("shared");
        let sub = Config {
            max_rounds: Some(1),
            ..ctx.cfg.test_clone()
        };
        assert!(Arc::ptr_eq(&ctx.cfg.unlocked_tools, &sub.unlocked_tools));
        assert!(Arc::ptr_eq(
            &ctx.cfg.powershell_execution_gate,
            &sub.powershell_execution_gate
        ));
    }

    #[tokio::test]
    async fn same_session_compaction_preserves_deferred_unlock() {
        use crate::compact::{SUMMARY_BOUNDARY, SUMMARY_PREFIX};

        let source = Arc::new(OwnedSrv::new("srv__mutate", "mutated"));
        let ctx = with_provider(
            deferred_ctx_with_source("compaction-preserves-unlock", source.clone()),
            Provider::mock_scripted(vec![MockTurn::Blocks(vec![AssistantBlock::Text {
                text: "summary".into(),
            }])]),
        );
        search_select(&ctx, "srv__mutate").await;
        let receipts_before = ctx.cfg.unlocked_tools.receipts();
        let surface_before = tool_surface(&ctx);

        let mut history = History::new(ctx.cfg.offload_dir.clone());
        history.record(Message::user_text("old"));
        history.record(Message::assistant(vec![ContentBlock::Text {
            text: "old answer".into(),
        }]));
        history.record(Message::user_text("current"));
        let stats = crate::compact::run_compaction(
            &ctx.cfg,
            "mock",
            &mut history,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert_eq!(stats.summarized, 1);
        assert_eq!(stats.kept, 2);
        assert_eq!(
            history.messages()[1],
            kloop_protocol::Message::injected(
                kloop_protocol::Injected::ContextSummary,
                format!("{SUMMARY_PREFIX}{SUMMARY_BOUNDARY}summary"),
            )
        );
        assert_eq!(
            ctx.cfg.unlocked_tools.receipts(),
            receipts_before,
            "same-session compaction must preserve the exact live receipt"
        );
        assert_eq!(
            tool_surface(&ctx),
            surface_before,
            "same-session compaction must not perturb the provider tool surface"
        );
        assert_eq!(
            run_tool("srv__mutate", json!({}), &ctx).await,
            ("mutated".into(), false)
        );
        assert_eq!(source.calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn conversation_reset_revokes_live_receipts() {
        let ctx = deferred_ctx("conversation-reset");
        search_select(&ctx, "srv__web_search").await;
        assert_eq!(
            run_tool("srv__web_search", json!({}), &ctx).await,
            ("ran srv__web_search".into(), false)
        );

        // `/clear` and rewind start a new session; its receipts start empty.
        let ctx = crate::tools::testutil::test_ctx_with_cfg(
            0,
            Arc::new(ctx.cfg.fresh_session(String::new()).unwrap()),
        );
        let (output, is_error) = run_tool("srv__web_search", json!({}), &ctx).await;
        assert!(is_error, "{output}");
        assert!(output.contains("deferred and not loaded yet"), "{output}");
    }

    #[tokio::test]
    async fn subagent_has_fresh_receipts_and_cannot_use_a_shared_parent_receipt() {
        let ctx = deferred_ctx("child-scope");
        run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        let workspace = ctx.cfg.effective_workspace();
        let child = ctx
            .cfg
            .subagent_from(&workspace, None, "agent-999".parse().unwrap());
        assert!(!Arc::ptr_eq(&ctx.cfg.unlocked_tools, &child.unlocked_tools));
        assert!(child.unlocked_tools.tool_names().is_empty());

        let mut child_ctx = ctx.clone();
        child_ctx.depth = 1;
        child_ctx.cfg = Arc::new(child);
        let (out, is_error) = run_tool("srv__web_search", json!({}), &child_ctx).await;
        assert!(is_error, "{out}");

        let mut forged = child_ctx.cfg.test_clone();
        forged.unlocked_tools = Arc::clone(&ctx.cfg.unlocked_tools);
        child_ctx.cfg = Arc::new(forged);
        let (out, is_error) = run_tool("srv__web_search", json!({}), &child_ctx).await;
        assert!(is_error, "{out}");
        assert!(out.contains("deferred and not loaded yet"), "{out}");
    }

    #[tokio::test]
    async fn allowlist_change_requires_a_scope_specific_receipt() {
        let ctx = deferred_ctx("allowlist-scope");
        run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        let mut restricted = ctx.cfg.test_clone();
        restricted.tool_allowlist = Some(Arc::new(
            ["tool_search".to_string(), "srv__web_search".to_string()]
                .into_iter()
                .collect(),
        ));
        let mut restricted_ctx = ctx.clone();
        restricted_ctx.cfg = Arc::new(restricted);

        let (out, is_error) = run_tool("srv__web_search", json!({}), &restricted_ctx).await;
        assert!(is_error, "{out}");
        run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &restricted_ctx,
        )
        .await;
        assert_eq!(
            run_tool("srv__web_search", json!({}), &restricted_ctx).await,
            ("ran srv__web_search".into(), false)
        );
    }

    #[test]
    fn independent_sessions_do_not_share_the_powershell_gate() {
        let first = deferred_ctx("powershell-gate-first");
        let second = deferred_ctx("powershell-gate-second");
        assert!(!Arc::ptr_eq(
            &first.cfg.powershell_execution_gate,
            &second.cfg.powershell_execution_gate
        ));
    }

    #[test]
    fn tool_search_is_an_ordering_barrier() {
        assert!(!crate::tools::is_concurrency_safe(
            "tool_search",
            &json!({"query": "x"}),
            &[]
        ));
    }

    #[tokio::test]
    async fn same_response_search_then_readonly_call_observes_request_order() {
        let ctx = deferred_ctx("same-response-search-first");
        let results = crate::tools::dispatch_tools(
            vec![
                (
                    "search".into(),
                    "tool_search".into(),
                    json!({"query": "select:srv__web_search"}),
                ),
                ("call".into(), "srv__web_search".into(), json!({"q": "x"})),
            ],
            &ctx,
        )
        .await;
        assert!(matches!(
            &results[0],
            kloop_protocol::ContentBlock::ToolResult {
                is_error: false,
                ..
            }
        ));
        assert_eq!(
            results[1],
            kloop_protocol::ContentBlock::ToolResult {
                tool_use_id: "call".into(),
                content: "ran srv__web_search".into(),
                is_error: false,
            }
        );

        let ctx = deferred_ctx("same-response-call-first");
        let results = crate::tools::dispatch_tools(
            vec![
                ("call".into(), "srv__web_search".into(), json!({"q": "x"})),
                (
                    "search".into(),
                    "tool_search".into(),
                    json!({"query": "select:srv__web_search"}),
                ),
            ],
            &ctx,
        )
        .await;
        assert!(matches!(
            &results[0],
            kloop_protocol::ContentBlock::ToolResult { is_error: true, .. }
        ));
        assert!(matches!(
            &results[1],
            kloop_protocol::ContentBlock::ToolResult {
                is_error: false,
                ..
            }
        ));
    }

    /// The call_tool envelope is transparent: the gate judges the inner
    /// name (locked bounce, then success after unlock), and a malformed
    /// envelope reports usage instead of dispatching.
    #[tokio::test]
    async fn call_tool_unwraps_to_the_inner_call() {
        let ctx = deferred_ctx("call-tool");
        let wrapped = json!({"tool_name": "srv__web_search", "params": {"q": "x"}});

        let (out, is_error) = run_tool("call_tool", wrapped.clone(), &ctx).await;
        assert!(is_error);
        assert!(out.contains("tool 'srv__web_search' is deferred"), "{out}");

        run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        let (out, is_error) = run_tool("call_tool", wrapped, &ctx).await;
        assert!(!is_error, "{out}");
        assert_eq!(out, "ran srv__web_search");

        // params defaults to {} when omitted.
        let (out, is_error) =
            run_tool("call_tool", json!({"tool_name": "srv__web_search"}), &ctx).await;
        assert!(!is_error, "{out}");
        assert_eq!(out, "ran srv__web_search");

        let (out, is_error) = run_tool("call_tool", json!({"params": {}}), &ctx).await;
        assert!(is_error);
        assert!(
            out.contains("missing required string argument 'tool_name'"),
            "{out}"
        );
    }

    /// A turn normalizes a round once, and execution must not unwrap the
    /// result a second time. A double-wrapped envelope stays `call_tool` and
    /// reports the unwrapped-envelope error instead of running the inner tool
    /// that the single unwrap exposed.
    #[tokio::test]
    async fn a_double_wrapped_call_tool_is_not_unwrapped_twice() {
        let ctx = deferred_ctx("double-call-tool");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");

        let provider = Provider::mock(vec![
            vec![AssistantBlock::ToolUse {
                id: "t1".into(),
                name: "call_tool".into(),
                input: json!({
                    "tool_name": "call_tool",
                    "params": {"tool_name": "srv__web_search", "params": {"q": "x"}}
                }),
            }],
            vec![AssistantBlock::Text {
                text: "done".into(),
            }],
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        let cfg = Arc::new(cfg);
        let mut history = History::new(cfg.offload_dir.clone());
        history.record(Message::user_text("call it twice"));
        let ui: Arc<dyn crate::agent::Ui> = Arc::new(crate::tools::testutil::SilentUi);
        let outcome =
            crate::agent::run_turn(&cfg, &mut history, &ui, &CancellationToken::new(), 0).await;
        assert_eq!(outcome.reason, crate::agent::EndReason::Completed);

        let (content, is_error) = history
            .messages()
            .iter()
            .find_map(|message| match message.content.first() {
                Some(ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                }) if tool_use_id == "t1" => Some((content.as_text(), *is_error)),
                _ => None,
            })
            .expect("the double-wrapped call must get a result");
        assert!(is_error, "{content}");
        assert!(
            content.contains("envelope reached execution without being unwrapped"),
            "{content}"
        );
        assert!(!content.contains("ran srv__web_search"), "{content}");
    }

    /// The structured path normalizes the round once too: its ordinary
    /// calls must not be unwrapped again after `structured_output` is sieved
    /// out. Before the shared entry, a nested envelope here ran the inner tool.
    #[tokio::test]
    async fn a_structured_turn_also_unwraps_call_tool_once() {
        let ctx = deferred_ctx("structured-double-call-tool");
        let (out, is_error) = run_tool(
            "tool_search",
            json!({"query": "select:srv__web_search"}),
            &ctx,
        )
        .await;
        assert!(!is_error, "{out}");

        let provider = Provider::mock(vec![
            vec![AssistantBlock::ToolUse {
                id: "t1".into(),
                name: "call_tool".into(),
                input: json!({
                    "tool_name": "call_tool",
                    "params": {"tool_name": "srv__web_search", "params": {"q": "x"}}
                }),
            }],
            vec![AssistantBlock::ToolUse {
                id: "s1".into(),
                name: "structured_output".into(),
                input: json!({"ok": true}),
            }],
        ]);
        let mut cfg = ctx.cfg.test_clone();
        cfg.set_test_provider(provider);
        cfg.max_rounds = Some(10);
        let cfg = Arc::new(cfg);
        let schema = json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean"}},
            "required": ["ok"],
            "additionalProperties": false
        });
        let mut history = History::new(cfg.offload_dir.clone());
        history.record(Message::user_text("call it twice"));
        let ui: Arc<dyn crate::agent::Ui> = Arc::new(crate::tools::testutil::SilentUi);
        let outcome = crate::agent::run_structured_turn(
            &cfg,
            &mut history,
            &ui,
            &CancellationToken::new(),
            0,
            schema,
        )
        .await;
        assert_eq!(outcome.reason, crate::agent::EndReason::Completed);
        assert_eq!(outcome.structured_output, Some(json!({"ok": true})));

        let (content, is_error) = history
            .messages()
            .iter()
            .find_map(|message| match message.content.first() {
                Some(ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                }) if tool_use_id == "t1" => Some((content.as_text(), *is_error)),
                _ => None,
            })
            .expect("the double-wrapped call must get a result");
        assert!(is_error, "{content}");
        assert!(
            content.contains("envelope reached execution without being unwrapped"),
            "{content}"
        );
        assert!(!content.contains("ran srv__web_search"), "{content}");
    }

    /// An envelope field the schema does not declare is refused before the
    /// inner call runs; it used to be dropped silently by the unwrap step.
    #[tokio::test]
    async fn call_tool_rejects_an_unknown_envelope_field() {
        let ctx = deferred_ctx("call-tool-unknown");
        let (out, is_error) = run_tool(
            "call_tool",
            json!({"tool_name": "list_agents", "params": {}, "__unknown__": true}),
            &ctx,
        )
        .await;
        assert!(is_error, "{out}");
        assert!(out.contains("unknown field `__unknown__`"), "{out}");
    }

    /// Unwrapping happens before concurrency classification: a call_tool
    /// envelope around a read-only source tool batches as read-only.
    #[test]
    fn unwrap_happens_before_concurrency_classification() {
        let (name, input) = unwrap_call_tool(
            "call_tool".into(),
            json!({"tool_name": "srv__web_search", "params": {"q": "x"}}),
        );
        assert_eq!(name, "srv__web_search");
        assert_eq!(input, json!({"q": "x"}));

        // Non-envelopes and malformed envelopes pass through untouched.
        let (name, input) = unwrap_call_tool("bash".into(), json!({"command": "ls"}));
        assert_eq!((name.as_str(), &input), ("bash", &json!({"command": "ls"})));
        let (name, _) = unwrap_call_tool("call_tool".into(), json!({"params": {}}));
        assert_eq!(name, "call_tool");
    }
}
