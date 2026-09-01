//! Conformance against terva's **published** golden corpus.
//!
//! `testdata/golden.jsonl` is a verbatim copy of terva's
//! `packages/agent/connproto/testdata/golden.jsonl` — one
//! `{"name":…,"dir":…,"frame":…}` per line, the frame carried as a JSON
//! *string* so nobody re-encodes it on the way in. terva publishes it so
//! non-Go connectors stop hand-copying frame literals out of Go source:
//! a transcription drifts silently and nothing fails when it does. This
//! file used to be that transcription.
//!
//! Two directions, two kinds of assertion:
//!
//! - **Connector→host frames** are asserted **byte-exact on encode**. The
//!   payload is deserialized out of the golden frame, rebuilt as the
//!   tagged enum, and re-encoded; the bytes must match terva's exactly.
//!   Because the value comes from the corpus, this pins the **shape** and
//!   not the values: key order, a field terva emits that we do not model,
//!   and any `omitempty` divergence all fail (verified by probe), while a
//!   fixture whose `"zotbot"` became `"zotbot2"` would not — and should
//!   not, since nothing about our encoder is wrong in that case.
//! - **Host→connector frames** are asserted on **decode**: we never emit
//!   those, so their byte shape is the host's business. The sweep proves
//!   every one parses to the right variant; the named tests below pin
//!   what the values mean.
//!
//! [`every_case_is_classified`] is what keeps this honest as the corpus
//! grows: every line must be exactly one of the two, so a frame type
//! added upstream fails here instead of sitting unexercised. It decides
//! which is which by ROUND TRIP — whether our own types can re-encode
//! the frame, or parse it — not from a hand-kept list of names.
//!
//! The corpus now also publishes `dir` per line, which this crate does
//! not yet read (the sibling `terva-extproto` does). Deriving the split
//! locally and asserting it AGREES with the published `dir` would be
//! strictly stronger than either alone: it would catch a frame we model
//! on the wrong side, which round-tripping against ourselves cannot.
//!
//! The copy is verified against a real checkout by
//! [`the_vendored_corpus_matches_upstream`], which is env-gated —
//! released trees have no terva beside them, and a path into one must
//! never be baked into a published crate.

use serde::de::DeserializeOwned;
use terva_connproto::*;

/// Vendored from terva `packages/agent/connproto/testdata/golden.jsonl`.
/// Refresh with the env-gated drift check below, which prints the copy
/// command when the two diverge.
const CORPUS: &str = include_str!("testdata/golden.jsonl");

/// The env var naming an upstream `golden.jsonl` to check the vendored
/// copy against. Unset (the normal case, and the only case in a public
/// clone) skips that one test.
const UPSTREAM_ENV: &str = "TERVA_CONNPROTO_GOLDEN";

struct Case {
    name: String,
    frame: String,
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
                // A JSON *string*, not a nested object: the frame is
                // terva's exact bytes and must survive the envelope
                // without being re-encoded by whoever reads it.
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

/// Rebuild a connector→host frame from its golden bytes and re-encode it.
/// `None` means the corpus line is a frame the HOST emits — we never
/// produce those, so there is nothing of ours to hold to the bytes.
fn reencode(frame: &str) -> Option<String> {
    let rebuilt = match frame_type(frame).as_str() {
        "hello" => ConnFrame::Hello(payload(frame)),
        "connected" => ConnFrame::Connected(payload(frame)),
        "connect_error" => ConnFrame::ConnectError(payload(frame)),
        "chat_membership" => ConnFrame::ChatMembership(payload(frame)),
        "message" => ConnFrame::Message(payload(frame)),
        "result" => ConnFrame::Result(payload(frame)),
        "warn" => ConnFrame::Warn(payload(frame)),
        "message_edited" => ConnFrame::MessageEdited(payload(frame)),
        "message_deleted" => ConnFrame::MessageDeleted(payload(frame)),
        "reaction" => ConnFrame::Reaction(payload(frame)),
        "answer" => ConnFrame::Answer(payload(frame)),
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
        let Some(got) = reencode(&c.frame) else {
            continue;
        };
        assert_eq!(got, c.frame, "case {:?}", c.name);
    }
}

#[test]
fn every_frame_the_host_emits_parses_to_its_own_type() {
    for c in corpus() {
        if reencode(&c.frame).is_some() {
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

/// Every corpus line must be exactly one direction. A line that is
/// neither is a frame type this crate does not know about — which is the
/// whole point of consuming the published corpus instead of a copy: the
/// suite notices, rather than testing a shrinking fraction of it.
#[test]
fn every_case_is_classified() {
    for c in corpus() {
        let ours = reencode(&c.frame).is_some();
        let theirs = matches!(
            HostFrame::parse(c.frame.as_bytes()),
            Ok(ParsedHostFrame::Frame(_))
        );
        assert!(
            ours ^ theirs,
            "case {:?} (type {:?}): {}",
            c.name,
            frame_type(&c.frame),
            if ours {
                "classified in BOTH directions"
            } else {
                "neither encoded by us nor parsed as a host frame — a new frame type upstream?"
            }
        );
    }
}

/// Go's `encoding/json` escapes `<`, `>` and `&`; serde emits them
/// literally. Both are valid JSON and every decoder on both sides takes
/// either, so this never matters on the live wire — only for a
/// byte-exact oracle. terva guards its own corpus against acquiring one
/// (its `88e16cf5`); this is the same guard from the consuming end, so a
/// refresh that smuggles one in fails with a reason instead of as an
/// inexplicable byte mismatch in the encode sweep.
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
/// `TERVA_CONNPROTO_GOLDEN` (a path to terva's
/// `packages/agent/connproto/testdata/golden.jsonl`): a released tree has
/// no terva checkout beside it, and a path into one must never be baked
/// into a published crate.
#[test]
fn the_vendored_corpus_matches_upstream() {
    let Ok(path) = std::env::var(UPSTREAM_ENV) else {
        eprintln!("{UPSTREAM_ENV} unset — skipping the upstream drift check");
        return;
    };
    // Cargo runs tests with the cwd at the PACKAGE root, so a relative
    // path here resolves against crates/terva-connproto — pass an
    // absolute one.
    let upstream = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{UPSTREAM_ENV}={path}: {e} (relative paths resolve from the crate dir; use an absolute path)")
    });
    assert_eq!(
        upstream.trim_end(),
        CORPUS.trim_end(),
        "the vendored corpus has drifted from {path} — refresh it:\n  \
         cp {path} crates/terva-connproto/tests/testdata/golden.jsonl"
    );
}

// ---------------------------------------------------------------------------
// host → connector: what the values MEAN, over the same corpus lines
// ---------------------------------------------------------------------------

#[test]
fn golden_decode_hello_ack() {
    match parse(&case("hello_ack")) {
        HostFrame::HelloAck(ack) => {
            assert_eq!(ack.protocol, 1);
            assert_eq!(ack.zot_version, "1.2.3");
            assert_eq!(ack.terva_version, "");
            assert_eq!(ack.data_dir, "/home/u/.zot/connectors/discord/data");
            assert!(ack.capabilities.is_none());
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("hello_ack both naming eras")) {
        HostFrame::HelloAck(ack) => {
            assert_eq!(ack.zot_version, "1.2.3");
            assert_eq!(ack.terva_version, "1.2.3");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("hello_ack v2 features")) {
        HostFrame::HelloAck(ack) => {
            assert_eq!(ack.protocol, 2);
            let caps = ack.capabilities.expect("capabilities");
            assert_eq!(caps.features, vec!["message_ids", "chat_kinds"]);
        }
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_connect_and_shutdown() {
    assert_eq!(parse(&case("connect")), HostFrame::Connect);
    assert_eq!(parse(&case("shutdown")), HostFrame::Shutdown);
}

#[test]
fn golden_decode_send_variants() {
    let frame = parse(&case("send"));
    assert_eq!(frame.command_id(), Some("42"));
    match frame {
        HostFrame::Send(send) => {
            assert_eq!(send.chat_id, "c1");
            assert_eq!(send.reply_to, "m9");
            assert_eq!(send.text, "hello");
            assert!(send.speaker.is_none());
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("send empty text")) {
        HostFrame::Send(send) => {
            assert_eq!(send.text, "");
            assert_eq!(send.reply_to, "");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("send with speaker")) {
        HostFrame::Send(send) => {
            let speaker = send.speaker.expect("speaker");
            assert_eq!(speaker.key, "kaiku");
            assert_eq!(speaker.name, "Kaiku");
            assert_eq!(speaker.avatar_path, "/data/av/kaiku.png");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("send with name-only speaker")) {
        HostFrame::Send(send) => {
            let speaker = send.speaker.expect("speaker");
            assert_eq!(speaker.key, "aava");
            assert_eq!(speaker.avatar_path, "");
        }
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_send_image_send_file_typing() {
    match parse(&case("send_image")) {
        HostFrame::SendImage(f) => {
            assert_eq!(f.id, "43");
            assert_eq!(f.path, "/tmp/shot.png");
            assert_eq!(f.caption, "the bug");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("send_file")) {
        HostFrame::SendFile(f) => {
            assert_eq!(f.id, "44");
            assert_eq!(f.path, "/tmp/report.pdf");
            assert_eq!(f.caption, "");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    let typing = parse(&case("typing"));
    assert_eq!(typing.command_id(), None, "typing owes no result");
    match typing {
        HostFrame::Typing(t) => {
            assert_eq!(t.chat_id, "c1");
            assert_eq!(t.active, None, "absent active is the plain typing pulse");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    // Feature typing_stop: the same frame with active:false withdraws the
    // indicator. Still no result owed.
    let stop = parse(&case("typing stop"));
    assert_eq!(
        stop.command_id(),
        None,
        "a typing stop owes no result either"
    );
    match stop {
        HostFrame::Typing(t) => {
            assert_eq!(t.chat_id, "c1");
            assert_eq!(t.active, Some(false));
        }
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_ask_lifecycle() {
    match parse(&case("ask")) {
        HostFrame::Ask(ask) => {
            assert_eq!(ask.id, "a1");
            assert_eq!(ask.reply_to, "m12");
            // The em dashes are U+2014, exactly as in the corpus.
            assert_eq!(ask.text, "terva wants to run `rm -rf build/` — approve?");
            assert_eq!(ask.options.len(), 2);
            assert_eq!(ask.options[0].key, "approve");
            assert_eq!(ask.options[0].style, "affirm");
            assert_eq!(ask.options[0].hint, "👍");
            assert_eq!(ask.options[1].key, "deny");
            assert_eq!(ask.restrict_to, vec!["u1"]);
            assert_eq!(ask.expires_ms, 120000);
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("ask minimal")) {
        HostFrame::Ask(ask) => {
            assert_eq!(ask.options.len(), 2);
            assert!(ask.restrict_to.is_empty());
            assert_eq!(ask.expires_ms, 0);
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("ask_close")) {
        HostFrame::AskClose(close) => {
            assert_eq!(close.id, "a2");
            assert_eq!(close.ask_id, "a1");
            assert_eq!(close.outcome, "Approve — @drew");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("ask_close bare withdrawal")) {
        HostFrame::AskClose(close) => assert_eq!(close.outcome, ""),
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_message_commands() {
    match parse(&case("thread_start")) {
        HostFrame::ThreadStart(t) => {
            assert_eq!(t.from_message_id, "m-12");
            assert_eq!(t.name, "refactor: extract session core");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("thread_start anchorless")) {
        HostFrame::ThreadStart(t) => assert_eq!(t.from_message_id, ""),
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("edit")) {
        HostFrame::Edit(e) => {
            assert_eq!(e.message_id, "m-90");
            assert_eq!(e.text, "updated");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("react")) {
        HostFrame::React(r) => {
            assert_eq!(r.key, "👀");
            assert!(!r.remove);
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("react remove")) {
        HostFrame::React(r) => assert!(r.remove),
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(&case("delete")) {
        HostFrame::Delete(d) => assert_eq!(d.message_id, "m-90"),
        other => panic!("wrong frame: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Our own frames, read the way the HOST reads them: the same tolerant
// decoding, pinned on our structs. Sourced from the corpus so these move
// with it too.
// ---------------------------------------------------------------------------

#[test]
fn golden_decode_own_frames_tolerantly() {
    let hello: HelloFromConn = payload(&case("hello"));
    assert_eq!(hello.name, "discord");
    assert_eq!(hello.protocol_min, 1);
    assert_eq!(hello.capabilities.max_text_len, 2000);
    assert!(hello.capabilities.sends_images);

    let message: MessageFromConn = payload(&case("message with attachment kinds"));
    assert_eq!(message.chat_id, "c1");
    assert!(!message.attachments.is_empty());

    // An unknown field must not fail the decode: the host adds fields to
    // frames we already parse, and a connector that refused them would
    // break on every forward-compatible change.
    let result: ResultFromConn =
        serde_json::from_str(r#"{"type":"result","id":"42","error":"","future_field":true}"#)
            .expect("decode result with unknown field");
    assert_eq!(result.id, "42");
    assert_eq!(result.error, "");
}
