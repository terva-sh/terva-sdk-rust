//! The full golden-frame corpus, ported line-for-line from terva's
//! `packages/agent/connproto/connproto_test.go` (`TestGoldenFrames`,
//! `TestGoldenDecode`) — the conformance oracle.
//!
//! Connector→host frames are asserted byte-exact on ENCODE (serde emits
//! declaration-order keys; our structs mirror the Go field order). Host→
//! connector frames are asserted on DECODE — we never emit those, so their
//! byte shape is the host's business.
//!
//! One deliberate divergence: Go's encoder HTML-escapes `<`, `>`, `&` into
//! their \u-escape forms; serde_json emits them raw. Both are valid JSON,
//! both sides' decoders accept either, and no golden frame contains those
//! characters — byte equality holds over the whole corpus.

use terva_connproto::*;

fn encode(frame: &ConnFrame) -> String {
    serde_json::to_string(frame).expect("encode")
}

fn parse(line: &str) -> HostFrame {
    match HostFrame::parse(line.as_bytes()).expect("well-formed JSON") {
        ParsedHostFrame::Frame(frame) => frame,
        other => panic!("expected a known frame for {line:?}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// connector → host: byte-exact encode
// ---------------------------------------------------------------------------

#[test]
fn golden_encode_hello() {
    let cases: Vec<(&str, ConnFrame, &str)> = vec![
        (
            "hello",
            ConnFrame::Hello(HelloFromConn {
                name: "discord".into(),
                version: "1.0.0".into(),
                protocol_min: 1,
                protocol_max: 1,
                capabilities: Capabilities {
                    max_text_len: 2000,
                    typing_refresh_ms: 8000,
                    sends_images: true,
                    sends_files: true,
                    ..Default::default()
                },
                secrets: None,
            }),
            r#"{"type":"hello","name":"discord","version":"1.0.0","protocol_min":1,"protocol_max":1,"capabilities":{"max_text_len":2000,"typing_refresh_ms":8000,"sends_images":true,"sends_files":true}}"#,
        ),
        (
            "hello minimal capabilities",
            ConnFrame::Hello(HelloFromConn {
                name: "irc".into(),
                protocol_min: 1,
                protocol_max: 1,
                ..Default::default()
            }),
            r#"{"type":"hello","name":"irc","protocol_min":1,"protocol_max":1,"capabilities":{}}"#,
        ),
        (
            "hello with min_edit_interval",
            ConnFrame::Hello(HelloFromConn {
                name: "discord".into(),
                protocol_min: 1,
                protocol_max: 2,
                capabilities: Capabilities {
                    features: vec!["edits_out".into()],
                    min_edit_interval_ms: 1000,
                    ..Default::default()
                },
                ..Default::default()
            }),
            r#"{"type":"hello","name":"discord","protocol_min":1,"protocol_max":2,"capabilities":{"features":["edits_out"],"min_edit_interval_ms":1000}}"#,
        ),
    ];
    for (name, frame, want) in &cases {
        assert_eq!(&encode(frame), want, "case {name}");
    }
}

#[test]
fn golden_encode_connect_lifecycle() {
    let cases: Vec<(&str, ConnFrame, &str)> = vec![
        (
            "connected",
            ConnFrame::Connected(ConnectedFromConn {
                id: "1234".into(),
                username: "zotbot".into(),
            }),
            r#"{"type":"connected","id":"1234","username":"zotbot"}"#,
        ),
        (
            "connect_error",
            ConnFrame::ConnectError(ConnectErrorFromConn {
                error: "bad token".into(),
            }),
            r#"{"type":"connect_error","error":"bad token"}"#,
        ),
    ];
    for (name, frame, want) in &cases {
        assert_eq!(&encode(frame), want, "case {name}");
    }
}

#[test]
fn golden_encode_message() {
    let cases: Vec<(&str, ConnFrame, &str)> = vec![
        (
            "message",
            ConnFrame::Message(MessageFromConn {
                chat_id: "c1".into(),
                user_id: "u1".into(),
                username: "drew".into(),
                reply_to: "m9".into(),
                text: "hi".into(),
                attachments: vec![Attachment {
                    mime_type: "image/png".into(),
                    path: "/data/in/abc.png".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            r#"{"type":"message","chat_id":"c1","user_id":"u1","username":"drew","reply_to":"m9","text":"hi","attachments":[{"mime_type":"image/png","path":"/data/in/abc.png"}]}"#,
        ),
        (
            "message bare",
            ConnFrame::Message(MessageFromConn {
                chat_id: "c1".into(),
                user_id: "u1".into(),
                ..Default::default()
            }),
            r#"{"type":"message","chat_id":"c1","user_id":"u1"}"#,
        ),
        (
            "message v2 identity",
            ConnFrame::Message(MessageFromConn {
                id: "m10".into(),
                ts: 1751469000123,
                chat_id: "c1".into(),
                chat_kind: "group".into(),
                chat_title: "ops".into(),
                user_id: "u1".into(),
                username: "drew".into(),
                reply_to: "m9".into(),
                text: "hi".into(),
                ..Default::default()
            }),
            r#"{"type":"message","id":"m10","ts":1751469000123,"chat_id":"c1","chat_kind":"group","chat_title":"ops","user_id":"u1","username":"drew","reply_to":"m9","text":"hi"}"#,
        ),
        (
            "message with entities",
            ConnFrame::Message(MessageFromConn {
                id: "m1".into(),
                chat_id: "c1".into(),
                chat_kind: "group".into(),
                user_id: "u1".into(),
                text: "hey @tervabot look".into(),
                entities: vec![
                    Entity {
                        kind: "bot_mention".into(),
                        offset: 4,
                        length: 9,
                        ..Default::default()
                    },
                    Entity {
                        kind: "mention".into(),
                        offset: 20,
                        length: 5,
                        user_id: "u9".into(),
                    },
                ],
                ..Default::default()
            }),
            r#"{"type":"message","id":"m1","chat_id":"c1","chat_kind":"group","user_id":"u1","text":"hey @tervabot look","entities":[{"kind":"bot_mention","offset":4,"length":9},{"kind":"mention","offset":20,"length":5,"user_id":"u9"}]}"#,
        ),
        (
            "message with attachment kinds",
            ConnFrame::Message(MessageFromConn {
                id: "m1".into(),
                chat_id: "c1".into(),
                user_id: "u1".into(),
                attachments: vec![Attachment {
                    mime_type: "audio/ogg".into(),
                    path: "/d/v.ogg".into(),
                    kind: "voice".into(),
                    name: "voice.ogg".into(),
                    size: 38112,
                    duration_ms: 4200,
                    caption: "listen to this".into(),
                }],
                ..Default::default()
            }),
            r#"{"type":"message","id":"m1","chat_id":"c1","user_id":"u1","attachments":[{"mime_type":"audio/ogg","path":"/d/v.ogg","kind":"voice","name":"voice.ogg","size":38112,"duration_ms":4200,"caption":"listen to this"}]}"#,
        ),
    ];
    for (name, frame, want) in &cases {
        assert_eq!(&encode(frame), want, "case {name}");
    }
}

#[test]
fn golden_encode_membership_and_events() {
    let cases: Vec<(&str, ConnFrame, &str)> = vec![
        (
            "chat_membership added",
            ConnFrame::ChatMembership(ChatMembershipFromConn {
                chat: MembershipChat {
                    id: "c9".into(),
                    kind: "group".into(),
                    title: "ops".into(),
                },
                change: "added".into(),
                by_user_id: "u1".into(),
                by_username: "drew".into(),
                ..Default::default()
            }),
            r#"{"type":"chat_membership","chat":{"id":"c9","kind":"group","title":"ops"},"change":"added","by_user_id":"u1","by_username":"drew"}"#,
        ),
        (
            "chat_membership removed minimal",
            ConnFrame::ChatMembership(ChatMembershipFromConn {
                chat: MembershipChat {
                    id: "c9".into(),
                    ..Default::default()
                },
                change: "removed".into(),
                ..Default::default()
            }),
            r#"{"type":"chat_membership","chat":{"id":"c9"},"change":"removed"}"#,
        ),
        (
            "message_edited",
            ConnFrame::MessageEdited(MessageEditedFromConn {
                chat_id: "c1".into(),
                id: "m10".into(),
                ts: 1751469000123,
                text: "fixed typo".into(),
                entities: vec![Entity {
                    kind: "bot_mention".into(),
                    offset: 0,
                    length: 4,
                    ..Default::default()
                }],
            }),
            r#"{"type":"message_edited","chat_id":"c1","id":"m10","ts":1751469000123,"text":"fixed typo","entities":[{"kind":"bot_mention","offset":0,"length":4}]}"#,
        ),
        (
            "message_deleted",
            ConnFrame::MessageDeleted(MessageDeletedFromConn {
                chat_id: "c1".into(),
                id: "m10".into(),
            }),
            r#"{"type":"message_deleted","chat_id":"c1","id":"m10"}"#,
        ),
        (
            "reaction added",
            ConnFrame::Reaction(ReactionFromConn {
                chat_id: "c1".into(),
                message_id: "m-90".into(),
                user_id: "u1".into(),
                username: "drew".into(),
                key: "👍".into(),
                removed: false,
            }),
            r#"{"type":"reaction","chat_id":"c1","message_id":"m-90","user_id":"u1","username":"drew","key":"👍"}"#,
        ),
        (
            "reaction removed",
            ConnFrame::Reaction(ReactionFromConn {
                chat_id: "c1".into(),
                message_id: "m-90".into(),
                user_id: "u1".into(),
                key: "👍".into(),
                removed: true,
                ..Default::default()
            }),
            r#"{"type":"reaction","chat_id":"c1","message_id":"m-90","user_id":"u1","key":"👍","removed":true}"#,
        ),
    ];
    for (name, frame, want) in &cases {
        assert_eq!(&encode(frame), want, "case {name}");
    }
}

#[test]
fn golden_encode_result_warn_answer() {
    let cases: Vec<(&str, ConnFrame, &str)> = vec![
        (
            "result ok",
            ConnFrame::Result(ResultFromConn {
                id: "42".into(),
                ..Default::default()
            }),
            r#"{"type":"result","id":"42"}"#,
        ),
        (
            "result v2 message id",
            ConnFrame::Result(ResultFromConn {
                id: "42".into(),
                message_id: "m77".into(),
                ..Default::default()
            }),
            r#"{"type":"result","id":"42","message_id":"m77"}"#,
        ),
        (
            "result thread chat id",
            ConnFrame::Result(ResultFromConn {
                id: "t1".into(),
                chat_id: "c1.t-99".into(),
                ..Default::default()
            }),
            r#"{"type":"result","id":"t1","chat_id":"c1.t-99"}"#,
        ),
        (
            "result error",
            ConnFrame::Result(ResultFromConn {
                id: "42".into(),
                error: "rate limited".into(),
                ..Default::default()
            }),
            r#"{"type":"result","id":"42","error":"rate limited"}"#,
        ),
        (
            "warn",
            ConnFrame::Warn(WarnFromConn {
                message: "gateway reconnecting".into(),
            }),
            r#"{"type":"warn","message":"gateway reconnecting"}"#,
        ),
        (
            "answer attested",
            ConnFrame::Answer(AnswerFromConn {
                ask_id: "a1".into(),
                key: "approve".into(),
                user_id: "u1".into(),
                username: "drew".into(),
                attestation: ATTESTATION_ATTESTED.into(),
            }),
            r#"{"type":"answer","ask_id":"a1","key":"approve","user_id":"u1","username":"drew","attestation":"attested"}"#,
        ),
        (
            "answer minimal",
            ConnFrame::Answer(AnswerFromConn {
                ask_id: "a1".into(),
                key: "deny".into(),
                user_id: "u2".into(),
                ..Default::default()
            }),
            r#"{"type":"answer","ask_id":"a1","key":"deny","user_id":"u2"}"#,
        ),
    ];
    for (name, frame, want) in &cases {
        assert_eq!(&encode(frame), want, "case {name}");
    }
}

// ---------------------------------------------------------------------------
// host → connector: decode assertions over the exact golden lines
// ---------------------------------------------------------------------------

#[test]
fn golden_decode_hello_ack() {
    match parse(
        r#"{"type":"hello_ack","protocol":1,"zot_version":"1.2.3","data_dir":"/home/u/.zot/connectors/discord/data"}"#,
    ) {
        HostFrame::HelloAck(ack) => {
            assert_eq!(ack.protocol, 1);
            assert_eq!(ack.zot_version, "1.2.3");
            assert_eq!(ack.terva_version, "");
            assert_eq!(ack.data_dir, "/home/u/.zot/connectors/discord/data");
            assert!(ack.capabilities.is_none());
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(
        r#"{"type":"hello_ack","protocol":1,"zot_version":"1.2.3","terva_version":"1.2.3"}"#,
    ) {
        HostFrame::HelloAck(ack) => {
            assert_eq!(ack.zot_version, "1.2.3");
            assert_eq!(ack.terva_version, "1.2.3");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(
        r#"{"type":"hello_ack","protocol":2,"terva_version":"1.2.3","capabilities":{"features":["message_ids","chat_kinds"]}}"#,
    ) {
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
    assert_eq!(parse(r#"{"type":"connect"}"#), HostFrame::Connect);
    assert_eq!(parse(r#"{"type":"shutdown"}"#), HostFrame::Shutdown);
}

#[test]
fn golden_decode_send_variants() {
    let frame = parse(r#"{"type":"send","id":"42","chat_id":"c1","reply_to":"m9","text":"hello"}"#);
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
    match parse(r#"{"type":"send","id":"42","chat_id":"c1","text":""}"#) {
        HostFrame::Send(send) => {
            assert_eq!(send.text, "");
            assert_eq!(send.reply_to, "");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(
        r#"{"type":"send","id":"s1","chat_id":"c1","text":"The airlock hisses open.","speaker":{"key":"kaiku","name":"Kaiku","avatar_path":"/data/av/kaiku.png"}}"#,
    ) {
        HostFrame::Send(send) => {
            let speaker = send.speaker.expect("speaker");
            assert_eq!(speaker.key, "kaiku");
            assert_eq!(speaker.name, "Kaiku");
            assert_eq!(speaker.avatar_path, "/data/av/kaiku.png");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(
        r#"{"type":"send","id":"s2","chat_id":"c1","text":"hello","speaker":{"key":"aava","name":"Aava"}}"#,
    ) {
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
    match parse(
        r#"{"type":"send_image","id":"43","chat_id":"c1","path":"/tmp/shot.png","caption":"the bug"}"#,
    ) {
        HostFrame::SendImage(f) => {
            assert_eq!(f.id, "43");
            assert_eq!(f.path, "/tmp/shot.png");
            assert_eq!(f.caption, "the bug");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"send_file","id":"44","chat_id":"c1","path":"/tmp/report.pdf"}"#) {
        HostFrame::SendFile(f) => {
            assert_eq!(f.id, "44");
            assert_eq!(f.path, "/tmp/report.pdf");
            assert_eq!(f.caption, "");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    let typing = parse(r#"{"type":"typing","chat_id":"c1"}"#);
    assert_eq!(typing.command_id(), None, "typing owes no result");
    match typing {
        HostFrame::Typing(t) => assert_eq!(t.chat_id, "c1"),
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_ask_lifecycle() {
    // NB: the em dashes below are U+2014 exactly as in the Go corpus.
    match parse(
        r#"{"type":"ask","id":"a1","chat_id":"c1","reply_to":"m12","text":"terva wants to run `rm -rf build/` — approve?","options":[{"key":"approve","label":"Approve","style":"affirm","hint":"👍"},{"key":"deny","label":"Deny","style":"deny","hint":"👎"}],"restrict_to":["u1"],"expires_ms":120000}"#,
    ) {
        HostFrame::Ask(ask) => {
            assert_eq!(ask.id, "a1");
            assert_eq!(ask.reply_to, "m12");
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
    match parse(
        r#"{"type":"ask","id":"a1","chat_id":"c1","text":"pick one","options":[{"key":"a","label":"A"},{"key":"b","label":"B"}]}"#,
    ) {
        HostFrame::Ask(ask) => {
            assert_eq!(ask.options.len(), 2);
            assert!(ask.restrict_to.is_empty());
            assert_eq!(ask.expires_ms, 0);
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"ask_close","id":"a2","ask_id":"a1","outcome":"Approve — @drew"}"#) {
        HostFrame::AskClose(close) => {
            assert_eq!(close.id, "a2");
            assert_eq!(close.ask_id, "a1");
            assert_eq!(close.outcome, "Approve — @drew");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"ask_close","id":"a2","ask_id":"a1"}"#) {
        HostFrame::AskClose(close) => assert_eq!(close.outcome, ""),
        other => panic!("wrong frame: {other:?}"),
    }
}

#[test]
fn golden_decode_message_commands() {
    match parse(
        r#"{"type":"thread_start","id":"t1","chat_id":"c1","from_message_id":"m-12","name":"refactor: extract session core"}"#,
    ) {
        HostFrame::ThreadStart(t) => {
            assert_eq!(t.from_message_id, "m-12");
            assert_eq!(t.name, "refactor: extract session core");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"thread_start","id":"t2","chat_id":"c1","name":"sidebar"}"#) {
        HostFrame::ThreadStart(t) => assert_eq!(t.from_message_id, ""),
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"edit","id":"e1","chat_id":"c1","message_id":"m-90","text":"updated"}"#)
    {
        HostFrame::Edit(e) => {
            assert_eq!(e.message_id, "m-90");
            assert_eq!(e.text, "updated");
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"react","id":"r1","chat_id":"c1","message_id":"m-12","key":"👀"}"#) {
        HostFrame::React(r) => {
            assert_eq!(r.key, "👀");
            assert!(!r.remove);
        }
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(
        r#"{"type":"react","id":"r2","chat_id":"c1","message_id":"m-12","key":"👀","remove":true}"#,
    ) {
        HostFrame::React(r) => assert!(r.remove),
        other => panic!("wrong frame: {other:?}"),
    }
    match parse(r#"{"type":"delete","id":"d1","chat_id":"c1","message_id":"m-90"}"#) {
        HostFrame::Delete(d) => assert_eq!(d.message_id, "m-90"),
        other => panic!("wrong frame: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TestGoldenDecode: the host-side decode fixtures (our frames as the host
// reads them) — we pin the same tolerant decoding on our own structs.
// ---------------------------------------------------------------------------

#[test]
fn golden_decode_own_frames_tolerantly() {
    // serde ignores the unknown "type" key when decoding the bare struct.
    let hello: HelloFromConn = serde_json::from_str(
        r#"{"type":"hello","name":"discord","version":"1.0.0","protocol_min":1,"protocol_max":2,"capabilities":{"max_text_len":2000,"typing_refresh_ms":8000,"sends_images":true}}"#,
    )
    .expect("decode hello");
    assert_eq!(hello.name, "discord");
    assert_eq!(hello.protocol_min, 1);
    assert_eq!(hello.protocol_max, 2);
    assert_eq!(hello.capabilities.max_text_len, 2000);
    assert!(hello.capabilities.sends_images);
    assert!(!hello.capabilities.sends_files);

    let message: MessageFromConn = serde_json::from_str(
        r#"{"type":"message","chat_id":"c1","user_id":"u1","attachments":[{"mime_type":"image/png","path":"/d/a.png"}]}"#,
    )
    .expect("decode message");
    assert_eq!(message.chat_id, "c1");
    assert_eq!(message.attachments.len(), 1);
    assert_eq!(message.attachments[0].path, "/d/a.png");

    let result: ResultFromConn =
        serde_json::from_str(r#"{"type":"result","id":"42","error":"","future_field":true}"#)
            .expect("decode result with unknown field");
    assert_eq!(result.id, "42");
    assert_eq!(result.error, "");
}
