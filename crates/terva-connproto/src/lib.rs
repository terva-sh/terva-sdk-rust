//! connproto frame types — terva's connector protocol, versions 1..2.
//!
//! Mirrors `terva/packages/agent/connproto/connproto.go` struct-for-struct and
//! field-for-field, in the same declaration order, so our serialized frames
//! are byte-compatible with terva's published golden corpus
//! (`connproto/testdata/golden.jsonl`, vendored). Do not reorder fields or
//! rename keys — the schema is pinned on the terva side by golden tests and
//! on ours by `tests/golden.rs`.
//!
//! Direction naming follows the Go source: `*FromConn` frames are ours to
//! produce (stdout), `*FromHost` frames are terva's (stdin). Decoding is
//! tolerant: unknown fields are ignored, unknown frame types decode to `None`
//! and are the caller's to log and skip.
//!
//! # Protocol compatibility
//!
//! Speaks **connproto v1..2**. Frames this crate produces are asserted
//! byte-exact against terva's PUBLISHED `golden.jsonl`, vendored into
//! `tests/testdata/` and driven case by case; host frames are asserted on
//! decode. Byte equality with Go's HTML-escaping encoder is guaranteed
//! rather than lucky: terva guards its corpus against acquiring a `<`,
//! `>` or `&`, and `tests/golden.rs` re-checks the vendored copy. A
//! connproto v3 on the host side requires re-mirroring here before
//! declaring it in `hello`.

use serde::{Deserialize, Serialize};

/// Attestation grades for `answer.attestation`.
pub const ATTESTATION_ATTESTED: &str = "attested";
pub const ATTESTATION_BEST_EFFORT: &str = "best_effort";

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Go marshals a nil slice as `null` (e.g. `"options":null` on an ask built
/// from a nil `Options`), and Go's decoder treats `null` as a no-op. serde
/// would reject it — so every Vec field decodes `null` as empty instead of
/// failing the whole frame.
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Two-sided capability declaration. On `hello` it means "I produce these";
/// on `hello_ack` it means "the host consumes these".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    #[serde(skip_serializing_if = "is_zero")]
    pub max_text_len: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub typing_refresh_ms: i64,
    #[serde(skip_serializing_if = "is_false")]
    pub sends_images: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub sends_files: bool,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub features: Vec<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub min_edit_interval_ms: i64,
}

/// Inbound attachment reference. `path` must live inside the host-assigned
/// `data_dir` — the host containment-checks, then consumes the file.
/// `kind` ∈ image | audio | voice | video | document | sticker; "" = image.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attachment {
    pub mime_type: String,
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub size: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub duration_ms: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub caption: String,
}

/// Text span markup. Offsets and lengths are Unicode code points over the
/// message `text`; offset 0 length 0 means "present but not locatable".
/// Kinds: bot_mention (drives group mention-gating), mention, code, link.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entity {
    pub kind: String,
    pub offset: i64,
    pub length: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user_id: String,
}

/// Chat identity carried by `chat_membership`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MembershipChat {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
}

/// Cast identity on `send` (feature speaker:full / speaker:name_only).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Speaker {
    pub key: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub avatar_path: String,
}

/// One selectable option of an `ask`. `style` ∈ affirm | deny | "".
/// `hint` is an emoji for reaction-rendered widgets. Keys and hints are
/// cleartext even on E2EE services — never encode sensitive content there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskOption {
    pub key: String,
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub style: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

// ---------------------------------------------------------------------------
// connector → terva
// ---------------------------------------------------------------------------

/// First frame on the wire, within 3 s of spawn — before any service work.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelloFromConn {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    pub protocol_min: i64,
    pub protocol_max: i64,
    pub capabilities: Capabilities,
    /// Declares the connector's own age recipient and the JSON Pointers in
    /// its state file that hold sealed values, so the host can re-seal them
    /// during a key rotation without ever holding the connector's private
    /// key. Additive and optional — an older connector omits it, an older
    /// host ignores it, so no protocol bump. The handshake is the ONLY
    /// source the host trusts for a recipient: the state file is writable
    /// by anything that can write `$TERVA_HOME`, so a recipient read from
    /// there would upgrade "can write this file" into "can read everything
    /// written to it from now on".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secrets: Option<SecretsDecl>,
}

/// A connector's declaration of how it keeps its own secrets — a
/// declaration, not a request; nothing waits on a reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretsDecl {
    /// The connector's age public key (`age1…`).
    pub recipient: String,
    /// JSON Pointers into the connector's state file. Declared rather than
    /// discovered: scanning for the encryption marker proves what IS
    /// sealed, never what SHOULD have been.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// Successful `connect` — the service session is live.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectedFromConn {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
}

/// Permanent connect failure (bad credentials — not transient network).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectErrorFromConn {
    pub error: String,
}

/// The bot's own membership changed in a chat (feature chat_membership).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatMembershipFromConn {
    pub chat: MembershipChat,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope_id: String,
    /// "added" | "removed"
    pub change: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by_user_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by_username: String,
}

/// An inbound service message. `chat_kind` ∈ dm | group | thread | channel;
/// "" reads as dm.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageFromConn {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub ts: i64,
    pub chat_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chat_kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chat_title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope_id: String,
    /// The containing chat for a thread, negotiated through `chat_parents`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent_chat_id: String,
    /// Explicit `dm`, `group`, or `channel`; empty grants no inheritance.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent_chat_kind: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reply_to: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub entities: Vec<Entity>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub attachments: Vec<Attachment>,
}

/// Exactly one per id-carrying host command. Non-empty `error` = failure.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResultFromConn {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chat_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// Non-fatal trouble worth surfacing (transient network, dropped oversize…).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WarnFromConn {
    pub message: String,
}

/// A message was edited (feature edits_in). `id` = the ORIGINAL message id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageEditedFromConn {
    pub chat_id: String,
    pub id: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub ts: i64,
    pub text: String,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub entities: Vec<Entity>,
}

/// A message was deleted (feature deletes_in).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageDeletedFromConn {
    pub chat_id: String,
    pub id: String,
}

/// A reaction was added or removed (feature reactions_in). Keys are opaque.
/// Reactions are a lossy channel — nothing security-relevant may ride them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReactionFromConn {
    pub chat_id: String,
    pub message_id: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    pub key: String,
    #[serde(skip_serializing_if = "is_false")]
    pub removed: bool,
}

/// A user answered an open ask. Zero or more per ask, until ask_close.
/// `attestation` must be honest: "attested" only when the platform proves
/// the responder's identity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnswerFromConn {
    pub ask_id: String,
    pub key: String,
    pub user_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub attestation: String,
}

/// Every frame this connector can put on the wire, tagged like the Go side.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum ConnFrame {
    #[serde(rename = "hello")]
    Hello(HelloFromConn),
    #[serde(rename = "connected")]
    Connected(ConnectedFromConn),
    #[serde(rename = "connect_error")]
    ConnectError(ConnectErrorFromConn),
    #[serde(rename = "chat_membership")]
    ChatMembership(ChatMembershipFromConn),
    #[serde(rename = "message")]
    Message(MessageFromConn),
    #[serde(rename = "result")]
    Result(ResultFromConn),
    #[serde(rename = "warn")]
    Warn(WarnFromConn),
    #[serde(rename = "message_edited")]
    MessageEdited(MessageEditedFromConn),
    #[serde(rename = "message_deleted")]
    MessageDeleted(MessageDeletedFromConn),
    #[serde(rename = "reaction")]
    Reaction(ReactionFromConn),
    #[serde(rename = "answer")]
    Answer(AnswerFromConn),
}

impl ConnFrame {
    /// The wire `type` tag, for diagnostics (e.g. naming a dropped frame).
    pub fn type_name(&self) -> &'static str {
        match self {
            ConnFrame::Hello(_) => "hello",
            ConnFrame::Connected(_) => "connected",
            ConnFrame::ConnectError(_) => "connect_error",
            ConnFrame::ChatMembership(_) => "chat_membership",
            ConnFrame::Message(_) => "message",
            ConnFrame::Result(_) => "result",
            ConnFrame::Warn(_) => "warn",
            ConnFrame::MessageEdited(_) => "message_edited",
            ConnFrame::MessageDeleted(_) => "message_deleted",
            ConnFrame::Reaction(_) => "reaction",
            ConnFrame::Answer(_) => "answer",
        }
    }
}

// ---------------------------------------------------------------------------
// terva → connector
// ---------------------------------------------------------------------------

/// Handshake answer. `protocol` is the negotiated version; refuse it outside
/// our [min, max]. `data_dir` is where inbound attachments must be staged.
/// `capabilities.features` (protocol ≥ 2) is what the host consumes.
/// `zot_version` is the frozen legacy key — read `terva_version` first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelloAckFromHost {
    pub protocol: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub zot_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub terva_version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub data_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendFromHost {
    pub id: String,
    pub chat_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reply_to: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<Speaker>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendImageFromHost {
    pub id: String,
    pub chat_id: String,
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub caption: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SendFileFromHost {
    pub id: String,
    pub chat_id: String,
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub caption: String,
}

/// Fire-and-forget; no id, no result. Re-asserted every typing_refresh_ms.
/// `active` absent means typing; `Some(false)` is the stop signal (feature
/// `typing_stop`), which the host sends once after the reply — and only to
/// a connector that declared the feature, since one that never learned the
/// field would read it as one more start.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypingFromHost {
    pub chat_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskFromHost {
    pub id: String,
    pub chat_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reply_to: String,
    pub text: String,
    #[serde(deserialize_with = "null_default")]
    pub options: Vec<AskOption>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "null_default"
    )]
    pub restrict_to: Vec<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub expires_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditFromHost {
    pub id: String,
    pub chat_id: String,
    pub message_id: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReactFromHost {
    pub id: String,
    pub chat_id: String,
    pub message_id: String,
    pub key: String,
    #[serde(skip_serializing_if = "is_false")]
    pub remove: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeleteFromHost {
    pub id: String,
    pub chat_id: String,
    pub message_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadStartFromHost {
    pub id: String,
    pub chat_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from_message_id: String,
    pub name: String,
}

/// Ends an ask. Render `outcome` into the widget (e.g. edit the ask message)
/// and stop translating reactions for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskCloseFromHost {
    pub id: String,
    pub ask_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub outcome: String,
}

/// The minimal `{type, id}` envelope of a host frame — recoverable even when
/// the full body fails to decode, so an id-carrying command can still be
/// answered with an error `result` instead of starving the host's 30 s
/// timeout (the Go connsdk silently drops these; we deliberately do better).
#[derive(Debug, Clone, PartialEq)]
pub struct FrameEnvelope {
    pub frame_type: String,
    /// Empty when the frame carries no string `id`.
    pub id: String,
}

/// Outcome of parsing one well-formed JSON line from the host.
#[derive(Debug)]
pub enum ParsedHostFrame {
    /// A frame type we understand, fully decoded.
    Frame(HostFrame),
    /// Unknown frame type — tolerated by contract: log and skip (answer an
    /// error result first when it carries an id).
    Unknown(FrameEnvelope),
    /// A known frame type whose body failed to decode.
    Invalid(FrameEnvelope, serde_json::Error),
}

/// Every host frame we understand.
#[derive(Debug, Clone, PartialEq)]
pub enum HostFrame {
    HelloAck(HelloAckFromHost),
    Connect,
    Send(SendFromHost),
    SendImage(SendImageFromHost),
    SendFile(SendFileFromHost),
    Typing(TypingFromHost),
    Ask(AskFromHost),
    Edit(EditFromHost),
    React(ReactFromHost),
    Delete(DeleteFromHost),
    ThreadStart(ThreadStartFromHost),
    AskClose(AskCloseFromHost),
    Shutdown,
}

impl HostFrame {
    /// The wire name, for logs.
    pub fn type_name(&self) -> &'static str {
        match self {
            HostFrame::HelloAck(_) => "hello_ack",
            HostFrame::Connect => "connect",
            HostFrame::Send(_) => "send",
            HostFrame::SendImage(_) => "send_image",
            HostFrame::SendFile(_) => "send_file",
            HostFrame::Typing(_) => "typing",
            HostFrame::Ask(_) => "ask",
            HostFrame::Edit(_) => "edit",
            HostFrame::React(_) => "react",
            HostFrame::Delete(_) => "delete",
            HostFrame::ThreadStart(_) => "thread_start",
            HostFrame::AskClose(_) => "ask_close",
            HostFrame::Shutdown => "shutdown",
        }
    }

    /// Decode one frame line. `Err` = not JSON at all (nothing recoverable);
    /// everything else is a `ParsedHostFrame` the serve loop dispatches on.
    pub fn parse(line: &[u8]) -> Result<ParsedHostFrame, serde_json::Error> {
        let value: serde_json::Value = serde_json::from_slice(line)?;
        let envelope = FrameEnvelope {
            frame_type: value
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            id: value
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or("")
                .to_string(),
        };
        let decoded = match envelope.frame_type.as_str() {
            "hello_ack" => serde_json::from_value(value).map(HostFrame::HelloAck),
            "connect" => Ok(HostFrame::Connect),
            "send" => serde_json::from_value(value).map(HostFrame::Send),
            "send_image" => serde_json::from_value(value).map(HostFrame::SendImage),
            "send_file" => serde_json::from_value(value).map(HostFrame::SendFile),
            "typing" => serde_json::from_value(value).map(HostFrame::Typing),
            "ask" => serde_json::from_value(value).map(HostFrame::Ask),
            "edit" => serde_json::from_value(value).map(HostFrame::Edit),
            "react" => serde_json::from_value(value).map(HostFrame::React),
            "delete" => serde_json::from_value(value).map(HostFrame::Delete),
            "thread_start" => serde_json::from_value(value).map(HostFrame::ThreadStart),
            "ask_close" => serde_json::from_value(value).map(HostFrame::AskClose),
            "shutdown" => Ok(HostFrame::Shutdown),
            _ => return Ok(ParsedHostFrame::Unknown(envelope)),
        };
        match decoded {
            Ok(frame) => Ok(ParsedHostFrame::Frame(frame)),
            Err(err) => Ok(ParsedHostFrame::Invalid(envelope, err)),
        }
    }

    /// The correlation id for commands that owe exactly one `result`;
    /// `None` for handshake/typing/shutdown frames.
    pub fn command_id(&self) -> Option<&str> {
        match self {
            HostFrame::Send(f) => Some(&f.id),
            HostFrame::SendImage(f) => Some(&f.id),
            HostFrame::SendFile(f) => Some(&f.id),
            HostFrame::Ask(f) => Some(&f.id),
            HostFrame::Edit(f) => Some(&f.id),
            HostFrame::React(f) => Some(&f.id),
            HostFrame::Delete(f) => Some(&f.id),
            HostFrame::ThreadStart(f) => Some(&f.id),
            HostFrame::AskClose(f) => Some(&f.id),
            HostFrame::HelloAck(_)
            | HostFrame::Connect
            | HostFrame::Typing(_)
            | HostFrame::Shutdown => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(frame: &ConnFrame) -> String {
        serde_json::to_string(frame).expect("encode")
    }

    // Byte-exact against the shapes the Go golden corpus pins
    // (terva/packages/agent/connproto/connproto_test.go). Field order matters:
    // serde emits declaration order, which mirrors the Go structs.
    #[test]
    fn golden_hello_minimal_capabilities() {
        let frame = ConnFrame::Hello(HelloFromConn {
            name: "matrix".into(),
            version: "0.1.0".into(),
            protocol_min: 2,
            protocol_max: 2,
            capabilities: Capabilities::default(),
            secrets: None,
        });
        assert_eq!(
            encode(&frame),
            r#"{"type":"hello","name":"matrix","version":"0.1.0","protocol_min":2,"protocol_max":2,"capabilities":{}}"#
        );
    }

    // The secrets declaration is additive: absent stays absent (pinned by the
    // golden above), and when present it mirrors Go's SecretsDecl field order
    // (recipient, then paths — paths omitted when empty).
    #[test]
    fn hello_secrets_declaration_shape() {
        let frame = ConnFrame::Hello(HelloFromConn {
            name: "matrix".into(),
            protocol_min: 1,
            protocol_max: 2,
            secrets: Some(SecretsDecl {
                recipient: "age1qqnc7wxlj7qktav9zuaf5rnjhs0f5cvd3s8b25g4wyddjm2dq4vqu2gyxs".into(),
                paths: vec!["/access_token".into()],
            }),
            ..Default::default()
        });
        assert_eq!(
            encode(&frame),
            r#"{"type":"hello","name":"matrix","protocol_min":1,"protocol_max":2,"capabilities":{},"secrets":{"recipient":"age1qqnc7wxlj7qktav9zuaf5rnjhs0f5cvd3s8b25g4wyddjm2dq4vqu2gyxs","paths":["/access_token"]}}"#
        );

        // A declaration with no paths omits them (Go omitempty parity), and a
        // host that predates the field simply never reads it — decode of a
        // secrets-free hello yields None.
        let bare = ConnFrame::Hello(HelloFromConn {
            name: "irc".into(),
            protocol_min: 1,
            protocol_max: 1,
            secrets: Some(SecretsDecl {
                recipient: "age1qqnc7wxlj7qktav9zuaf5rnjhs0f5cvd3s8b25g4wyddjm2dq4vqu2gyxs".into(),
                paths: vec![],
            }),
            ..Default::default()
        });
        assert!(encode(&bare).ends_with(
            r#""secrets":{"recipient":"age1qqnc7wxlj7qktav9zuaf5rnjhs0f5cvd3s8b25g4wyddjm2dq4vqu2gyxs"}}"#
        ));

        let decoded: HelloFromConn = serde_json::from_str(
            r#"{"name":"irc","protocol_min":1,"protocol_max":1,"capabilities":{}}"#,
        )
        .expect("decode");
        assert!(decoded.secrets.is_none());
    }

    #[test]
    fn golden_message_v2_identity() {
        let frame = ConnFrame::Message(MessageFromConn {
            id: "m1".into(),
            ts: 1751469000123,
            chat_id: "c1".into(),
            chat_kind: "dm".into(),
            user_id: "u1".into(),
            username: "drew".into(),
            text: "hi".into(),
            ..Default::default()
        });
        assert_eq!(
            encode(&frame),
            r#"{"type":"message","id":"m1","ts":1751469000123,"chat_id":"c1","chat_kind":"dm","user_id":"u1","username":"drew","text":"hi"}"#
        );
    }

    #[test]
    fn golden_result_success_and_error() {
        let ok = ConnFrame::Result(ResultFromConn {
            id: "143022123456-1".into(),
            message_id: "m2".into(),
            ..Default::default()
        });
        assert_eq!(
            encode(&ok),
            r#"{"type":"result","id":"143022123456-1","message_id":"m2"}"#
        );
        let err = ConnFrame::Result(ResultFromConn {
            id: "143022123456-2".into(),
            error: "no such chat".into(),
            ..Default::default()
        });
        assert_eq!(
            encode(&err),
            r#"{"type":"result","id":"143022123456-2","error":"no such chat"}"#
        );
    }

    #[test]
    fn golden_connected() {
        let frame = ConnFrame::Connected(ConnectedFromConn {
            id: "@bot:example.org".into(),
            username: "bot".into(),
        });
        assert_eq!(
            encode(&frame),
            r#"{"type":"connected","id":"@bot:example.org","username":"bot"}"#
        );
    }

    fn parse_frame(line: &[u8]) -> HostFrame {
        match HostFrame::parse(line).expect("parse") {
            ParsedHostFrame::Frame(frame) => frame,
            other => panic!("expected a known frame, got {other:?}"),
        }
    }

    #[test]
    fn decode_hello_ack_with_host_features() {
        let line = br#"{"type":"hello_ack","protocol":2,"terva_version":"0.131.1","data_dir":"/tmp/x/data","capabilities":{"features":["message_ids","asks"]}}"#;
        match parse_frame(line) {
            HostFrame::HelloAck(ack) => {
                assert_eq!(ack.protocol, 2);
                assert_eq!(ack.terva_version, "0.131.1");
                assert_eq!(ack.data_dir, "/tmp/x/data");
                let caps = ack.capabilities.expect("capabilities");
                assert_eq!(caps.features, vec!["message_ids", "asks"]);
            }
            other => panic!("wrong frame: {other:?}"),
        }
    }

    #[test]
    fn decode_send_and_command_id() {
        let line = br#"{"type":"send","id":"143022123456-1","chat_id":"c1","text":"hello back"}"#;
        let frame = parse_frame(line);
        assert_eq!(frame.command_id(), Some("143022123456-1"));
        match frame {
            HostFrame::Send(send) => {
                assert_eq!(send.chat_id, "c1");
                assert_eq!(send.text, "hello back");
                assert!(send.speaker.is_none());
            }
            other => panic!("wrong frame: {other:?}"),
        }
    }

    #[test]
    fn decode_tolerates_unknown_fields() {
        let line = br#"{"type":"shutdown","some_future_field":{"nested":true}}"#;
        assert_eq!(parse_frame(line), HostFrame::Shutdown);
    }

    #[test]
    fn decode_unknown_type_keeps_the_envelope() {
        let line = br#"{"type":"event","id":"e-1","source":"webhook"}"#;
        match HostFrame::parse(line).expect("parse") {
            ParsedHostFrame::Unknown(env) => {
                assert_eq!(env.frame_type, "event");
                assert_eq!(env.id, "e-1");
            }
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn decode_bad_body_keeps_the_envelope() {
        // chat_id has the wrong type: the body fails but the id survives, so
        // the serve loop can still answer an error result.
        let line = br#"{"type":"send","id":"s-9","chat_id":42,"text":"hi"}"#;
        match HostFrame::parse(line).expect("parse") {
            ParsedHostFrame::Invalid(env, _err) => {
                assert_eq!(env.frame_type, "send");
                assert_eq!(env.id, "s-9");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn decode_null_vecs_as_empty() {
        // Go marshals nil slices as null; serde must not reject the frame.
        let line = br#"{"type":"ask","id":"a1","chat_id":"c1","text":"pick","options":null,"restrict_to":null}"#;
        match parse_frame(line) {
            HostFrame::Ask(ask) => {
                assert!(ask.options.is_empty());
                assert!(ask.restrict_to.is_empty());
            }
            other => panic!("wrong frame: {other:?}"),
        }
    }

    #[test]
    fn decode_malformed_is_error() {
        assert!(HostFrame::parse(b"{not json").is_err());
    }
}
