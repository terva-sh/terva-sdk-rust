//! extproto frame types — terva's extension protocol, versions 1..6.
//!
//! Mirrors `terva/packages/agent/extproto/extproto.go` struct-for-struct
//! and field-for-field, in the same declaration order, so our serialized
//! frames are byte-compatible with the Go golden corpus
//! (`extproto_test.go`, `TestGoldenFrames`). Do not reorder fields or
//! rename keys — the schema is pinned on the terva side by golden tests
//! and on ours by `tests/golden.rs`.
//!
//! # Protocol compatibility
//!
//! Mirrors the **extension protocol 1..6** vocabulary. Frames the
//! extension produces are asserted byte-exact against the corpus
//! mirrored from the host's `extproto_test.go`; host frames on decode.
//! The protocol-5 chat tunnel carries **connproto** frames verbatim
//! (`RawValue` passthrough) — inner-protocol versioning rides inside the
//! tunnel and never bumps this protocol.
//!
//! Direction naming follows the Go source: `*FromExt` frames are the
//! extension's to produce (stdout), `*FromHost` frames are terva's
//! (stdin); `ChatFrame` (the protocol-5 connector tunnel envelope) flows
//! both ways, carrying one connproto frame **verbatim** — its payload is
//! a raw value precisely so this crate never parses (or perturbs) the
//! inner vocabulary. Decoding is tolerant: unknown fields are ignored,
//! `null` collections read as empty, and unknown frame types surface as
//! [`ParsedHostFrame::Unknown`] for the caller to log and skip.
//!
//! Protocol history (from the Go source): 1 baseline; 2 session identity
//! on `session_start`; 3 refreshable context + host tool calls + session
//! reads; 4 per-session tool withdrawal; 5 the connector role
//! (experimental) — `register_connector` plus the `chat_open` / `chat` /
//! `chat_close` / `chat_down` envelope; 6 extension secrets —
//! `secret_set` / `secret_get` / `secret_delete` / `secret_list` let an
//! extension keep credentials it acquires at RUNTIME without writing them
//! to `ext-data/` in the clear. The host seals them into its own scoped
//! store; scoping is HOST-enforced (the driver substitutes the calling
//! extension's manifest name — the frames carry no scope to forge). These
//! BLOCK on a reply, so an extension that needs them declares
//! `min_protocol(6)` rather than hanging against a v5 host.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// The wire revision this crate speaks (`extproto.ProtocolVersion`).
pub const PROTOCOL_VERSION: i64 = 6;

/// Frame cap, shared with every terva stdio protocol.
pub use terva_wire::MAX_FRAME_BYTES;

/// `extproto.MaxToolCallBytes` — the host caps serialized `tool_call`
/// args below the frame cap so the extension can always read them.
pub const MAX_TOOL_CALL_BYTES: usize = 1 << 20;

// Lifecycle event names the host emits to subscribed extensions.
pub const EVENT_SESSION_START: &str = "session_start";
pub const EVENT_SESSION_END: &str = "session_end";
pub const EVENT_TURN_START: &str = "turn_start";
pub const EVENT_TURN_END: &str = "turn_end";
pub const EVENT_RUN_END: &str = "run_end";
pub const EVENT_TOOL_CALL: &str = "tool_call";
pub const EVENT_TOOL_RESULT: &str = "tool_result";
pub const EVENT_USER_MESSAGE: &str = "user_message";
pub const EVENT_ASSISTANT_MESSAGE: &str = "assistant_message";
pub const EVENT_WORKSPACE_CHANGED: &str = "workspace_changed";
pub const EVENT_COMPACT_START: &str = "compact_start";
pub const EVENT_TRANSCRIPT_COMPACTED: &str = "transcript_compacted";
pub const EVENT_CONFIG_UPDATE: &str = "config_update";

/// The canonical, ordered list of host-emitted lifecycle events
/// (`extproto.KnownEvents`).
pub const KNOWN_EVENTS: &[&str] = &[
    EVENT_SESSION_START,
    EVENT_SESSION_END,
    EVENT_TURN_START,
    EVENT_TURN_END,
    EVENT_RUN_END,
    EVENT_TOOL_CALL,
    EVENT_TOOL_RESULT,
    EVENT_USER_MESSAGE,
    EVENT_ASSISTANT_MESSAGE,
    EVENT_WORKSPACE_CHANGED,
    EVENT_COMPACT_START,
    EVENT_TRANSCRIPT_COMPACTED,
    EVENT_CONFIG_UPDATE,
];

/// Whether `name` is a host-emitted lifecycle event. Informational, like
/// the Go original — never used to reject an optimistic subscription.
pub fn is_known_event(name: &str) -> bool {
    KNOWN_EVENTS.contains(&name)
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_f64(f: &f64) -> bool {
    *f == 0.0
}

/// Serialize a float the way Go's `encoding/json` does: a whole value
/// prints without a fractional part (`3`, not serde's `3.0`).
///
/// Both are the same JSON number and every decoder on both sides reads
/// either, so this never matters to a reader. It matters because these
/// bytes are held against terva's own: a meter widget from this SDK
/// should be byte-identical to one from the Go SDK, and "identical
/// except ours says 3.0" is a difference someone eventually has to
/// explain. Found by the published golden corpus — the hand-mirrored
/// table this crate used to carry had no widget cases at all, so it
/// could not have caught it.
///
/// Values too large for `i64`, and non-finite ones, fall through to
/// serde's float formatting; Go's exponent form differs there, but no
/// wire field is plausibly in that range.
fn serialize_go_float<S: serde::Serializer>(f: &f64, s: S) -> Result<S::Ok, S::Error> {
    if f.is_finite() && f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
        s.serialize_i64(*f as i64)
    } else {
        s.serialize_f64(*f)
    }
}

/// Go marshals a nil slice/map as `null`, and Go's decoder treats `null`
/// as a no-op; serde would reject it — so every collection field decodes
/// `null` as empty instead of failing the whole frame.
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Shared value types
// ---------------------------------------------------------------------------

/// One entry in a `workspace_changed` event: a workspace-relative path
/// and what happened to it during the turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FileChange {
    pub path: String,
    /// "added" | "modified" | "deleted"
    pub change: String,
}

/// One block of tool-result content (both directions).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ContentBlock {
    #[serde(rename = "type")]
    pub block_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mime_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub data: String,
}

impl ContentBlock {
    /// The common case: one text block.
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock {
            block_type: "text".into(),
            text: text.into(),
            ..Default::default()
        }
    }
}

/// An interactive panel: `Lines` is the text-frontend fallback, `Widgets`
/// the optional rich tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PanelSpec {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub footer: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<Widget>,
}

/// One node of the generic widget tree. `widget_type` discriminates
/// (heading|text|meter|keyvalue|table|list|group|note|action|divider);
/// the other fields are per-type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Widget {
    #[serde(rename = "type")]
    pub widget_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// default|muted|danger|ok|warn
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tone: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub level: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(
        skip_serializing_if = "is_zero_f64",
        serialize_with = "serialize_go_float"
    )]
    pub value: f64,
    #[serde(
        skip_serializing_if = "is_zero_f64",
        serialize_with = "serialize_go_float"
    )]
    pub max: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<WidgetKV>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<WidgetItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Widget>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub action_id: String,
}

/// One row of a keyvalue widget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WidgetKV {
    pub key: String,
    pub value: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip_serializing_if = "is_false")]
    pub mono: bool,
}

/// One entry of a list widget; `action_id` makes it a button.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WidgetItem {
    pub text: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tone: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub action_id: String,
}

/// One past session's metadata (`session_list` answers).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct SessionInfo {
    pub session_id: String,
    pub title: String,
    pub preview: String,
    pub messages: i64,
    #[serde(rename = "mtime")]
    pub mod_time: i64,
}

/// One transcript entry flattened to role + text (`session_data`).
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(default)]
pub struct SessionMessage {
    pub role: String,
    pub text: String,
}

/// The protocol-5 chat tunnel envelope, either direction: one connproto
/// frame rides in `frame` **verbatim** — opaque to this protocol, so
/// connproto can grow (and renegotiate its version) without extproto
/// changing at all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatFrame {
    /// Host-minted session id from `chat_open`; stale-session frames are
    /// dropped by both sides.
    pub id: String,
    pub frame: Box<RawValue>,
}

// ---------------------------------------------------------------------------
// Extension → host frames
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HelloFromExt {
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// Lowest host protocol this extension can run against; zero = no
    /// minimum (the pre-negotiation default).
    #[serde(skip_serializing_if = "is_zero")]
    pub min_protocol: i64,
}

/// Pre-hello progress from a launcher still building the real process;
/// each one restarts the host's hello deadline.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BootstrapFromExt {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RegisterCommandFromExt {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// Data-only hints for a tool card. Unknown body renderers fall back to text.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ToolDisplay {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redact: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterToolFromExt {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// JSON Schema for the tool's args, passed through byte-exact.
    pub schema: Box<RawValue>,
    /// The tool has no side effects (the MCP readOnlyHint analog).
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    /// Effect class (local-read / workspace-mutation / process-execution /
    /// network-read / external-mutation); empty falls back to `read_only`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub authority: String,
    /// Keep this tool advertised every turn even under lazy visibility.
    #[serde(default, skip_serializing_if = "is_false")]
    pub essential: bool,
    /// Optional display metadata; absence preserves the previous frame shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<ToolDisplay>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SubscribeFromExt {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub intercept: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EventInterceptResponseFromExt {
    pub id: String,
    #[serde(skip_serializing_if = "is_false")]
    pub block: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_args: Option<Box<RawValue>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub replace_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ToolResultFromExt {
    pub id: String,
    pub content: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "is_false")]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CommandResponseFromExt {
    pub id: String,
    pub action: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub insert: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub display: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_panel: Option<PanelSpec>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Ask the host to run one of ITS tools under its own permission gate —
/// the reverse of `tool_call` (protocol 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostToolCallFromExt {
    pub id: String,
    pub name: String,
    pub args: Box<RawValue>,
    /// Run without surfacing a model-visible result.
    #[serde(default, skip_serializing_if = "is_false")]
    pub silent: bool,
}

/// Ask for the active project's past sessions (protocol 3, read-only).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ListSessionsFromExt {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub project_id: String,
}

/// Ask for one session's transcript by id (protocol 3, read-only).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ReadSessionFromExt {
    pub id: String,
    pub session_id: String,
}

/// Store one secret under the calling extension's own scope (protocol 6).
/// The frame carries no scope: the host substitutes the extension's
/// manifest name, so there is nothing here to forge. An empty value
/// deletes, so a caller clearing a credential need not pick a verb.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecretSetFromExt {
    pub id: String,
    pub key: String,
    pub value: String,
}

/// Read back one secret the extension itself stored (protocol 6).
///
/// Deliberately NOT a way to read config secrets: those already arrive
/// opened, through `hello_ack` and `config_update`, and a third path to
/// one value is how they drift.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecretGetFromExt {
    pub id: String,
    pub key: String,
}

/// Forget one secret (protocol 6). Missing is not an error.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecretDeleteFromExt {
    pub id: String,
    pub key: String,
}

/// Ask for the extension's own key NAMES (protocol 6) — never values.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecretListFromExt {
    pub id: String,
}

/// Spontaneous panel open, uncoupled from any command invocation.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OpenPanelFromExt {
    pub panel: PanelSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PanelRenderFromExt {
    pub panel_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub footer: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<Widget>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PanelCloseFromExt {
    pub panel_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NotifyFromExt {
    pub level: String,
    pub message: String,
}

/// Invoke a slash command in the host's TUI as if the user typed it.
/// `text` must start with '/'. Reserved for internal/opt-in extensions.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SubmitSlashFromExt {
    pub text: String,
}

/// Queue a plain model prompt in the interactive host.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SubmitFromExt {
    pub text: String,
}

/// Static system-prompt guidance, sent during the register phase.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RegisterContextFromExt {
    pub text: String,
}

/// `register_context` you can send mid-session (protocol 3): replaces
/// the extension's static block; empty text clears it.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RefreshContextFromExt {
    pub text: String,
}

/// Wholesale snapshot of THIS extension's tools to hide for the session
/// (protocol 4). `all` hides everything; an empty list restores.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SetWithdrawnToolsFromExt {
    pub tools: Vec<String>,
    pub all: bool,
}

/// Set (or replace, by id) a dynamic per-turn context card.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ContextCardFromExt {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub text: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub priority: i64,
    /// Soft "review open work before closing" nudge while present.
    #[serde(skip_serializing_if = "is_false")]
    pub blocking: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ContextCardClearFromExt {
    pub id: String,
}

/// Set (or replace, by id) a status-bar segment; empty text clears it.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StatusSegmentFromExt {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
}

/// End the chat-tunnel session from the extension side (protocol 5).
/// With `error` set, the connector engine died and the host ends the
/// chat consumer with that reason; without, it confirms `chat_close`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ChatDownFromExt {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Every frame an extension can put on the wire, tagged like the Go side.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum ExtFrame {
    #[serde(rename = "hello")]
    Hello(HelloFromExt),
    #[serde(rename = "bootstrap")]
    Bootstrap(BootstrapFromExt),
    #[serde(rename = "register_command")]
    RegisterCommand(RegisterCommandFromExt),
    #[serde(rename = "register_tool")]
    RegisterTool(RegisterToolFromExt),
    #[serde(rename = "register_context")]
    RegisterContext(RegisterContextFromExt),
    #[serde(rename = "subscribe")]
    Subscribe(SubscribeFromExt),
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "refresh_context")]
    RefreshContext(RefreshContextFromExt),
    #[serde(rename = "set_withdrawn_tools")]
    SetWithdrawnTools(SetWithdrawnToolsFromExt),
    #[serde(rename = "host_tool_call")]
    HostToolCall(HostToolCallFromExt),
    #[serde(rename = "list_sessions")]
    ListSessions(ListSessionsFromExt),
    #[serde(rename = "read_session")]
    ReadSession(ReadSessionFromExt),
    #[serde(rename = "event_intercept_response")]
    EventInterceptResponse(EventInterceptResponseFromExt),
    #[serde(rename = "tool_result")]
    ToolResult(ToolResultFromExt),
    #[serde(rename = "command_response")]
    CommandResponse(CommandResponseFromExt),
    #[serde(rename = "open_panel")]
    OpenPanel(OpenPanelFromExt),
    #[serde(rename = "panel_render")]
    PanelRender(PanelRenderFromExt),
    #[serde(rename = "panel_close")]
    PanelClose(PanelCloseFromExt),
    #[serde(rename = "notify")]
    Notify(NotifyFromExt),
    #[serde(rename = "clear_notes")]
    ClearNotes,
    #[serde(rename = "submit_slash")]
    SubmitSlash(SubmitSlashFromExt),
    #[serde(rename = "submit")]
    Submit(SubmitFromExt),
    #[serde(rename = "context_card")]
    ContextCard(ContextCardFromExt),
    #[serde(rename = "context_card_clear")]
    ContextCardClear(ContextCardClearFromExt),
    #[serde(rename = "status_segment")]
    StatusSegment(StatusSegmentFromExt),
    #[serde(rename = "shutdown_ack")]
    ShutdownAck,
    #[serde(rename = "register_connector")]
    RegisterConnector,
    #[serde(rename = "chat")]
    Chat(ChatFrame),
    #[serde(rename = "chat_down")]
    ChatDown(ChatDownFromExt),
    #[serde(rename = "secret_set")]
    SecretSet(SecretSetFromExt),
    #[serde(rename = "secret_get")]
    SecretGet(SecretGetFromExt),
    #[serde(rename = "secret_delete")]
    SecretDelete(SecretDeleteFromExt),
    #[serde(rename = "secret_list")]
    SecretList(SecretListFromExt),
}

impl ExtFrame {
    /// The wire name, for logs.
    pub fn type_name(&self) -> &'static str {
        match self {
            ExtFrame::Hello(_) => "hello",
            ExtFrame::Bootstrap(_) => "bootstrap",
            ExtFrame::RegisterCommand(_) => "register_command",
            ExtFrame::RegisterTool(_) => "register_tool",
            ExtFrame::RegisterContext(_) => "register_context",
            ExtFrame::Subscribe(_) => "subscribe",
            ExtFrame::Ready => "ready",
            ExtFrame::RefreshContext(_) => "refresh_context",
            ExtFrame::SetWithdrawnTools(_) => "set_withdrawn_tools",
            ExtFrame::HostToolCall(_) => "host_tool_call",
            ExtFrame::ListSessions(_) => "list_sessions",
            ExtFrame::ReadSession(_) => "read_session",
            ExtFrame::EventInterceptResponse(_) => "event_intercept_response",
            ExtFrame::ToolResult(_) => "tool_result",
            ExtFrame::CommandResponse(_) => "command_response",
            ExtFrame::OpenPanel(_) => "open_panel",
            ExtFrame::PanelRender(_) => "panel_render",
            ExtFrame::PanelClose(_) => "panel_close",
            ExtFrame::Notify(_) => "notify",
            ExtFrame::ClearNotes => "clear_notes",
            ExtFrame::SubmitSlash(_) => "submit_slash",
            ExtFrame::Submit(_) => "submit",
            ExtFrame::ContextCard(_) => "context_card",
            ExtFrame::ContextCardClear(_) => "context_card_clear",
            ExtFrame::StatusSegment(_) => "status_segment",
            ExtFrame::ShutdownAck => "shutdown_ack",
            ExtFrame::RegisterConnector => "register_connector",
            ExtFrame::Chat(_) => "chat",
            ExtFrame::ChatDown(_) => "chat_down",
            ExtFrame::SecretSet(_) => "secret_set",
            ExtFrame::SecretGet(_) => "secret_get",
            ExtFrame::SecretDelete(_) => "secret_delete",
            ExtFrame::SecretList(_) => "secret_list",
        }
    }
}

// ---------------------------------------------------------------------------
// Host → extension frames
// ---------------------------------------------------------------------------

/// The host's identity and locations. `zot_version` and `terva_version`
/// carry the same value under both naming eras; read `terva_version`,
/// fall back to `zot_version`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct HelloAckFromHost {
    pub protocol_version: i64,
    pub zot_version: String,
    pub terva_version: String,
    pub provider: String,
    pub model: String,
    pub cwd: String,
    pub extension_dir: String,
    pub data_dir: String,
    /// The lifecycle events this host can emit; absent (older host)
    /// means "unknown — subscribe optimistically".
    #[serde(deserialize_with = "null_default")]
    pub supported_events: Vec<String>,
    /// Resolved config values for THIS extension, keyed by field key.
    /// Secrets are plaintext here (user-scoped config) — never log it.
    #[serde(deserialize_with = "null_default")]
    pub config: HashMap<String, Box<RawValue>>,
}

impl HelloAckFromHost {
    /// The host version under either naming era.
    pub fn host_version(&self) -> &str {
        if self.terva_version.is_empty() {
            &self.zot_version
        } else {
            &self.terva_version
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct CommandInvokedFromHost {
    pub id: String,
    pub name: String,
    pub args: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ToolCallFromHost {
    pub id: String,
    pub name: String,
    pub args: Option<Box<RawValue>>,
}

/// One subscribed lifecycle event. Which optional fields are set depends
/// on `event` (see the Go source's field comments); `session_start`
/// carries the session identity and the LIVE cwd/project (refreshed on
/// every switch, including `/cd` — unlike HelloAck's cwd, frozen at the
/// handshake).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct EventFromHost {
    pub event: String,
    pub step: i64,
    pub stop: String,
    pub error: String,
    pub tool_id: String,
    pub tool_name: String,
    pub tool_args: Option<Box<RawValue>>,
    pub text: String,
    pub is_error: bool,
    pub session_id: String,
    pub session_path: String,
    pub session_title: String,
    pub cwd: String,
    pub project_id: String,
    #[serde(deserialize_with = "null_default")]
    pub files: Vec<FileChange>,
    #[serde(deserialize_with = "null_default")]
    pub config: HashMap<String, Box<RawValue>>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct EventInterceptFromHost {
    pub id: String,
    pub event: String,
    pub tool_id: String,
    pub tool_name: String,
    pub tool_args: Option<Box<RawValue>>,
    pub step: i64,
    pub text: String,
}

/// A `host_tool_call` outcome, correlated by the extension's id.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct HostToolResultFromHost {
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub content: Vec<ContentBlock>,
    pub is_error: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SessionListFromHost {
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SessionDataFromHost {
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub messages: Vec<SessionMessage>,
    pub not_found: bool,
}

/// Answers `secret_get` (protocol 6). `found` distinguishes "absent" from
/// "present and empty" — an extension asking for a token it has not stored
/// yet is the normal first-run path, not an error.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SecretValueFromHost {
    pub id: String,
    pub found: bool,
    pub value: String,
    pub error: String,
}

/// Answers `secret_set` and `secret_delete` (protocol 6).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SecretAckFromHost {
    pub id: String,
    pub error: String,
}

/// Answers `secret_list` (protocol 6) with key NAMES only. Never values:
/// a listing surface that returns values is one mistake away from being a
/// listing surface that leaks.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SecretKeysFromHost {
    pub id: String,
    #[serde(deserialize_with = "null_default")]
    pub keys: Vec<String>,
    pub error: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct PanelKeyFromHost {
    pub panel_id: String,
    pub key: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct PanelResizeFromHost {
    pub panel_id: String,
    pub width: i64,
    pub height: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct PanelCloseFromHost {
    pub panel_id: String,
}

/// Open a chat-tunnel session (protocol 5); the extension answers by
/// starting its connector engine, whose first output is the inner
/// connproto hello wrapped in a `chat` envelope.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ChatOpenFromHost {
    pub id: String,
}

/// End the chat-tunnel session from the host side; the process stays
/// alive and its tools keep working (unlike connproto's shutdown).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ChatCloseFromHost {
    pub id: String,
}

/// The `{type, id}` envelope, recovered even when the body is malformed
/// — so an id-carrying request can still be answered with an error.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FrameEnvelope {
    pub frame_type: String,
    pub id: String,
}

/// One parsed line from the host.
// Variant sizes mirror the wire vocabulary (an event frame is naturally
// far bigger than an envelope); parse results are consumed immediately,
// never stored, so boxing would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum ParsedHostFrame {
    /// A frame type we understand, fully decoded.
    Frame(HostFrame),
    /// Unknown frame type — tolerated by contract: log and skip.
    Unknown(FrameEnvelope),
    /// A known frame type whose body failed to decode.
    Invalid(FrameEnvelope, serde_json::Error),
}

/// Every host frame we understand.
#[derive(Debug)]
pub enum HostFrame {
    HelloAck(HelloAckFromHost),
    CommandInvoked(CommandInvokedFromHost),
    ToolCall(ToolCallFromHost),
    Event(EventFromHost),
    EventIntercept(EventInterceptFromHost),
    HostToolResult(HostToolResultFromHost),
    SessionList(SessionListFromHost),
    SessionData(SessionDataFromHost),
    SecretValue(SecretValueFromHost),
    SecretAck(SecretAckFromHost),
    SecretKeys(SecretKeysFromHost),
    PanelKey(PanelKeyFromHost),
    PanelResize(PanelResizeFromHost),
    PanelClose(PanelCloseFromHost),
    ChatOpen(ChatOpenFromHost),
    Chat(ChatFrame),
    ChatClose(ChatCloseFromHost),
    Shutdown,
}

impl HostFrame {
    /// The wire name, for logs.
    pub fn type_name(&self) -> &'static str {
        match self {
            HostFrame::HelloAck(_) => "hello_ack",
            HostFrame::CommandInvoked(_) => "command_invoked",
            HostFrame::ToolCall(_) => "tool_call",
            HostFrame::Event(_) => "event",
            HostFrame::EventIntercept(_) => "event_intercept",
            HostFrame::HostToolResult(_) => "host_tool_result",
            HostFrame::SessionList(_) => "session_list",
            HostFrame::SessionData(_) => "session_data",
            HostFrame::SecretValue(_) => "secret_value",
            HostFrame::SecretAck(_) => "secret_ack",
            HostFrame::SecretKeys(_) => "secret_keys",
            HostFrame::PanelKey(_) => "panel_key",
            HostFrame::PanelResize(_) => "panel_resize",
            HostFrame::PanelClose(_) => "panel_close",
            HostFrame::ChatOpen(_) => "chat_open",
            HostFrame::Chat(_) => "chat",
            HostFrame::ChatClose(_) => "chat_close",
            HostFrame::Shutdown => "shutdown",
        }
    }

    /// Parse one wire line. Decodes each known type from the ORIGINAL
    /// bytes (not a `Value` tree) so raw passthrough fields — a tool
    /// call's args, the chat tunnel's inner frame — survive byte-exact.
    pub fn parse(line: &[u8]) -> Result<ParsedHostFrame, serde_json::Error> {
        let probe: serde_json::Value = serde_json::from_slice(line)?;
        let envelope = FrameEnvelope {
            frame_type: probe
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            id: probe
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or("")
                .to_string(),
        };
        let decoded = match envelope.frame_type.as_str() {
            "hello_ack" => serde_json::from_slice(line).map(HostFrame::HelloAck),
            "command_invoked" => serde_json::from_slice(line).map(HostFrame::CommandInvoked),
            "tool_call" => serde_json::from_slice(line).map(HostFrame::ToolCall),
            "event" => serde_json::from_slice(line).map(HostFrame::Event),
            "event_intercept" => serde_json::from_slice(line).map(HostFrame::EventIntercept),
            "host_tool_result" => serde_json::from_slice(line).map(HostFrame::HostToolResult),
            "session_list" => serde_json::from_slice(line).map(HostFrame::SessionList),
            "session_data" => serde_json::from_slice(line).map(HostFrame::SessionData),
            "secret_value" => serde_json::from_slice(line).map(HostFrame::SecretValue),
            "secret_ack" => serde_json::from_slice(line).map(HostFrame::SecretAck),
            "secret_keys" => serde_json::from_slice(line).map(HostFrame::SecretKeys),
            "panel_key" => serde_json::from_slice(line).map(HostFrame::PanelKey),
            "panel_resize" => serde_json::from_slice(line).map(HostFrame::PanelResize),
            "panel_close" => serde_json::from_slice(line).map(HostFrame::PanelClose),
            "chat_open" => serde_json::from_slice(line).map(HostFrame::ChatOpen),
            "chat" => serde_json::from_slice(line).map(HostFrame::Chat),
            "chat_close" => serde_json::from_slice(line).map(HostFrame::ChatClose),
            "shutdown" => Ok(HostFrame::Shutdown),
            _ => return Ok(ParsedHostFrame::Unknown(envelope)),
        };
        Ok(match decoded {
            Ok(frame) => ParsedHostFrame::Frame(frame),
            Err(err) => ParsedHostFrame::Invalid(envelope, err),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_frame_types_surface_the_envelope() {
        let parsed = HostFrame::parse(br#"{"type":"future_thing","id":"7"}"#).unwrap();
        let ParsedHostFrame::Unknown(env) = parsed else {
            panic!("expected Unknown, got {parsed:?}");
        };
        assert_eq!(env.frame_type, "future_thing");
        assert_eq!(env.id, "7");
    }

    #[test]
    fn malformed_known_bodies_recover_the_envelope() {
        // panel_resize with a string width fails its body decode.
        let parsed =
            HostFrame::parse(br#"{"type":"panel_resize","panel_id":"p","width":"wide"}"#).unwrap();
        assert!(
            matches!(parsed, ParsedHostFrame::Invalid(env, _) if env.frame_type == "panel_resize")
        );
    }

    #[test]
    fn null_collections_decode_as_empty() {
        let parsed =
            HostFrame::parse(br#"{"type":"session_list","id":"s1","sessions":null}"#).unwrap();
        let ParsedHostFrame::Frame(HostFrame::SessionList(list)) = parsed else {
            panic!("expected session_list");
        };
        assert!(list.sessions.is_empty());
    }

    #[test]
    fn is_known_event_matches_the_go_list() {
        assert!(is_known_event("session_start"));
        assert!(is_known_event("config_update"));
        assert!(!is_known_event("something_else"));
        assert_eq!(KNOWN_EVENTS.len(), 13);
    }
}
