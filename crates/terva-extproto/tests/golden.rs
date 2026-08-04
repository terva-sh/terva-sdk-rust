//! Conformance against terva's **published** golden corpus.
//!
//! `testdata/golden.jsonl` is a verbatim copy of terva's
//! `packages/agent/extproto/testdata/golden.jsonl` — one
//! `{"name":…,"dir":…,"frame":…}` per line, the frame carried as a JSON
//! *string* so nobody re-encodes it on the way in. This file used to be
//! a transcription of Go source literals, which is exactly what terva
//! published the fixture to end: a copy drifts silently, and nothing
//! anywhere fails when it does.
//!
//! It was also **incomplete and unable to say so**. The Go table it was
//! copied from held 41 cases against 49 frame types; the protocol-6
//! secret verbs had no entry at all, and this crate carried the receipt
//! in a comment — wire names "source-verified against extproto.go"
//! because the golden table did not cover them. The published corpus is
//! 89 cases over all 49 types, and terva's census guard (derived from
//! the Go AST, not a list) fails there when a type is added without one.
//! Consuming it is what turns coverage from a claim into a property.
//!
//! Three directions, because extproto has one connproto does not:
//!
//! - `ext_to_host` — asserted **byte-exact on encode**. The value is
//!   round-tripped out of the corpus, so this pins the **shape** and not
//!   the values: key order, a field terva emits that we do not model,
//!   and any `omitempty`/nullable-array divergence all fail (verified by
//!   probe); a fixture whose value changed does not, and should not.
//! - `host_to_ext` — asserted on **decode**: an extension never emits
//!   those, so their byte shape is the host's business.
//! - `both` — the `chat` tunnel envelope, which each side emits. Held to
//!   both assertions.
//!
//! The direction comes from the fixture, not from a table here. terva
//! derives it from the `FromExt`/`FromHost` suffix and refuses to
//! publish a type carrying neither, so a guess on this side would be a
//! worse copy of a fact it already ships.
//!
//! The copy is verified against a real checkout by
//! [`the_vendored_corpus_matches_upstream`], which is env-gated —
//! released trees have no terva beside them, and a path into one must
//! never be baked into a published crate.

use serde::de::DeserializeOwned;
use terva_extproto::*;

/// Vendored from terva `packages/agent/extproto/testdata/golden.jsonl`.
const CORPUS: &str = include_str!("testdata/golden.jsonl");

/// The env var naming an upstream `golden.jsonl` to check the vendored
/// copy against. Unset (the normal case, and the only case in a public
/// clone) skips that one test.
const UPSTREAM_ENV: &str = "TERVA_EXTPROTO_GOLDEN";

struct Case {
    name: String,
    dir: String,
    frame: String,
}

impl Case {
    fn encodes(&self) -> bool {
        self.dir == "ext_to_host" || self.dir == "both"
    }
    fn decodes(&self) -> bool {
        self.dir == "host_to_ext" || self.dir == "both"
    }
}

fn corpus() -> Vec<Case> {
    CORPUS
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let v: serde_json::Value =
                serde_json::from_str(line).expect("every corpus line is a JSON object");
            Case {
                name: v["name"].as_str().expect("name").to_string(),
                dir: v["dir"].as_str().expect("dir").to_string(),
                frame: v["frame"]
                    .as_str()
                    .expect("frame is a JSON string")
                    .to_string(),
            }
        })
        .collect()
}

/// The exact bytes terva emits for the named case. Panics when the name
/// is gone — an upstream rename has to fail loudly here rather than
/// quietly stop testing something.
fn case(name: &str) -> String {
    corpus()
        .into_iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no golden case named {name:?} — did the corpus rename it?"))
        .frame
}

fn frame_type(frame: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(frame).expect("frame is JSON");
    v["type"].as_str().unwrap_or_default().to_string()
}

fn payload<T: DeserializeOwned>(frame: &str) -> T {
    // serde ignores the unknown "type" tag when decoding the bare struct.
    serde_json::from_str(frame).unwrap_or_else(|e| panic!("decode payload from {frame}: {e}"))
}

/// Rebuild an extension→host frame from its golden bytes and re-encode
/// it. `None` means this crate has no `ExtFrame` for the type, which the
/// classification test turns into a failure when the corpus says the
/// extension emits it.
fn reencode(frame: &str) -> Option<String> {
    let rebuilt = match frame_type(frame).as_str() {
        "hello" => ExtFrame::Hello(payload(frame)),
        "bootstrap" => ExtFrame::Bootstrap(payload(frame)),
        "register_command" => ExtFrame::RegisterCommand(payload(frame)),
        "register_tool" => ExtFrame::RegisterTool(payload(frame)),
        "register_context" => ExtFrame::RegisterContext(payload(frame)),
        "refresh_context" => ExtFrame::RefreshContext(payload(frame)),
        "set_withdrawn_tools" => ExtFrame::SetWithdrawnTools(payload(frame)),
        "subscribe" => ExtFrame::Subscribe(payload(frame)),
        "ready" => ExtFrame::Ready,
        "host_tool_call" => ExtFrame::HostToolCall(payload(frame)),
        "list_sessions" => ExtFrame::ListSessions(payload(frame)),
        "read_session" => ExtFrame::ReadSession(payload(frame)),
        "event_intercept_response" => ExtFrame::EventInterceptResponse(payload(frame)),
        "tool_result" => ExtFrame::ToolResult(payload(frame)),
        "command_response" => ExtFrame::CommandResponse(payload(frame)),
        "open_panel" => ExtFrame::OpenPanel(payload(frame)),
        "panel_render" => ExtFrame::PanelRender(payload(frame)),
        "panel_close" => ExtFrame::PanelClose(payload(frame)),
        "notify" => ExtFrame::Notify(payload(frame)),
        "clear_notes" => ExtFrame::ClearNotes,
        "submit_slash" => ExtFrame::SubmitSlash(payload(frame)),
        "submit" => ExtFrame::Submit(payload(frame)),
        "context_card" => ExtFrame::ContextCard(payload(frame)),
        "context_card_clear" => ExtFrame::ContextCardClear(payload(frame)),
        "status_segment" => ExtFrame::StatusSegment(payload(frame)),
        "shutdown_ack" => ExtFrame::ShutdownAck,
        "register_connector" => ExtFrame::RegisterConnector,
        "chat" => ExtFrame::Chat(payload(frame)),
        "chat_down" => ExtFrame::ChatDown(payload(frame)),
        "secret_set" => ExtFrame::SecretSet(payload(frame)),
        "secret_get" => ExtFrame::SecretGet(payload(frame)),
        "secret_delete" => ExtFrame::SecretDelete(payload(frame)),
        "secret_list" => ExtFrame::SecretList(payload(frame)),
        _ => return None,
    };
    Some(serde_json::to_string(&rebuilt).expect("encode"))
}

fn parse(line: &str) -> HostFrame {
    match HostFrame::parse(line.as_bytes()).expect("well-formed JSON") {
        ParsedHostFrame::Frame(frame) => frame,
        other => panic!("expected a known frame for {line:?}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// The corpus-driven sweeps
// ---------------------------------------------------------------------------

#[test]
fn every_frame_we_emit_matches_the_published_bytes() {
    for c in corpus() {
        if !c.encodes() {
            continue;
        }
        let got = reencode(&c.frame)
            .unwrap_or_else(|| panic!("case {:?}: no ExtFrame for this type", c.name));
        assert_eq!(got, c.frame, "case {:?}", c.name);
    }
}

#[test]
fn every_frame_the_host_emits_parses_to_its_own_type() {
    for c in corpus() {
        if !c.decodes() {
            continue;
        }
        assert_eq!(
            parse(&c.frame).type_name(),
            frame_type(&c.frame),
            "case {:?}",
            c.name
        );
    }
}

/// The corpus declares a direction per frame; this crate must be able to
/// serve it. A type terva says the extension emits but we cannot encode
/// — or one it says the host emits but we cannot parse — is a gap, and
/// the point of consuming the published corpus is that the gap fails
/// here instead of being rediscovered months later by someone reading Go
/// source in another language.
#[test]
fn every_case_matches_its_declared_direction() {
    for c in corpus() {
        assert!(
            matches!(c.dir.as_str(), "ext_to_host" | "host_to_ext" | "both"),
            "case {:?}: unknown direction {:?}",
            c.name,
            c.dir
        );
        if c.encodes() {
            assert!(
                reencode(&c.frame).is_some(),
                "case {:?} (type {:?}) is declared {}, but this crate has no ExtFrame for it",
                c.name,
                frame_type(&c.frame),
                c.dir
            );
        }
        if c.decodes() {
            assert!(
                matches!(
                    HostFrame::parse(c.frame.as_bytes()),
                    Ok(ParsedHostFrame::Frame(_))
                ),
                "case {:?} (type {:?}) is declared {}, but this crate does not parse it",
                c.name,
                frame_type(&c.frame),
                c.dir
            );
        }
    }
}

/// Go's `encoding/json` escapes `<`, `>` and `&`; serde emits them
/// literally. Both are valid JSON and every decoder on both sides takes
/// either, so this never matters on the live wire — only for a
/// byte-exact oracle. terva guards its own corpus against acquiring one;
/// this is the same guard from the consuming end, so a refresh that
/// smuggles one in fails with a reason instead of as an inexplicable
/// byte mismatch in the encode sweep.
#[test]
fn the_corpus_stays_encoder_neutral() {
    for c in corpus() {
        for escape in ["\\u003c", "\\u003e", "\\u0026"] {
            assert!(
                !c.frame.contains(escape),
                "case {:?} carries {escape}: Go escapes it, serde does not, \
                 and byte-exactness cannot survive both",
                c.name
            );
        }
    }
}

/// Proves the vendored copy still IS terva's. Env-gated on
/// `TERVA_EXTPROTO_GOLDEN` (a path to terva's
/// `packages/agent/extproto/testdata/golden.jsonl`): a released tree has
/// no terva checkout beside it, and a path into one must never be baked
/// into a published crate.
#[test]
fn the_vendored_corpus_matches_upstream() {
    let Ok(path) = std::env::var(UPSTREAM_ENV) else {
        eprintln!("{UPSTREAM_ENV} unset — skipping the upstream drift check");
        return;
    };
    // Cargo runs tests with the cwd at the PACKAGE root, so a relative
    // path here resolves against crates/terva-extproto — pass an
    // absolute one.
    let upstream = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{UPSTREAM_ENV}={path}: {e} (relative paths resolve from the crate dir; use an absolute path)")
    });
    assert_eq!(
        upstream.trim_end(),
        CORPUS.trim_end(),
        "the vendored corpus has drifted from {path} — refresh it:\n  \
         cp {path} crates/terva-extproto/tests/testdata/golden.jsonl"
    );
}

// ---------------------------------------------------------------------------
// host → extension: what the values MEAN, over the same corpus lines
// ---------------------------------------------------------------------------

#[test]
fn golden_decode_hello_ack() {
    match parse(&case("hello_ack")) {
        HostFrame::HelloAck(ack) => {
            assert!(ack.protocol_version >= 1);
            assert!(!ack.host_version().is_empty());
        }
        other => panic!("wrong frame: {other:?}"),
    }
    // Both naming eras resolve through the same accessor: the field
    // moved from zot_version to terva_version and hosts still send both.
    match parse(&case("hello_ack both naming eras")) {
        HostFrame::HelloAck(ack) => assert!(!ack.host_version().is_empty()),
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_tool_call_and_shutdown() {
    match parse(&case("tool_call")) {
        HostFrame::ToolCall(call) => {
            assert!(!call.id.is_empty());
            assert!(!call.name.is_empty());
        }
        other => panic!("wrong frame: {other:?}"),
    }
    assert_eq!(parse(&case("shutdown")).type_name(), "shutdown");
}

/// The nullable arrays terva pins deliberately. Several Go fields carry
/// no `omitempty`, and a nil slice marshals as `null` where a Rust `Vec`
/// emits `[]` — so decoding has to read `null` as empty rather than
/// fail. Both cases are ordinary states, not errors: an extension
/// holding no secrets, and a session that does not exist.
#[test]
fn golden_decode_nullable_arrays() {
    match parse(&case("secret_keys empty")) {
        HostFrame::SecretKeys(keys) => assert!(keys.keys.is_empty()),
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("session_data not found")) {
        HostFrame::SessionData(data) => assert!(data.messages.is_empty()),
        other => panic!("wrong frame: {other:?}"),
    }
}
