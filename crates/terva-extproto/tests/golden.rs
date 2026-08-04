//! The golden-frame corpus, ported from terva's
//! `packages/agent/extproto/extproto_test.go` (`TestGoldenFrames`,
//! `TestGoldenDecode`) — the conformance oracle.
//!
//! Extension→host frames are asserted byte-exact on ENCODE (serde emits
//! declaration-order keys; our structs mirror the Go field order).
//! Host→extension frames are asserted on DECODE — an extension never
//! emits those, so their byte shape is the host's business. Same
//! deliberate divergence as connproto's corpus: Go HTML-escapes
//! `<`, `>`, `&` and serde does not; no golden frame contains them.

use serde_json::value::RawValue;
use terva_extproto::*;

fn raw(json: &str) -> Box<RawValue> {
    RawValue::from_string(json.to_string()).expect("valid raw json")
}

fn encode(frame: &ExtFrame) -> String {
    serde_json::to_string(frame).expect("encode")
}

fn parse(line: &str) -> HostFrame {
    match HostFrame::parse(line.as_bytes()).expect("well-formed JSON") {
        ParsedHostFrame::Frame(frame) => frame,
        other => panic!("expected a known frame for {line:?}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// extension → host: byte-exact encode
// ---------------------------------------------------------------------------

#[test]
fn golden_encode_registration_phase() {
    let cases: Vec<(&str, ExtFrame, &str)> = vec![
        (
            "hello",
            ExtFrame::Hello(HelloFromExt {
                name: "guard".into(),
                version: "1.0.0".into(),
                capabilities: vec!["commands".into()],
                ..Default::default()
            }),
            r#"{"type":"hello","name":"guard","version":"1.0.0","capabilities":["commands"]}"#,
        ),
        (
            "register_command",
            ExtFrame::RegisterCommand(RegisterCommandFromExt {
                name: "deploy".into(),
                description: "ship it".into(),
            }),
            r#"{"type":"register_command","name":"deploy","description":"ship it"}"#,
        ),
        (
            "register_tool",
            ExtFrame::RegisterTool(RegisterToolFromExt {
                name: "lookup".into(),
                description: String::new(),
                schema: raw(r#"{"type":"object"}"#),
                read_only: false,
                authority: String::new(),
                essential: false,
            }),
            r#"{"type":"register_tool","name":"lookup","schema":{"type":"object"}}"#,
        ),
        (
            "register_tool read-only",
            ExtFrame::RegisterTool(RegisterToolFromExt {
                name: "peek".into(),
                description: String::new(),
                schema: raw(r#"{"type":"object"}"#),
                read_only: true,
                authority: String::new(),
                essential: false,
            }),
            r#"{"type":"register_tool","name":"peek","schema":{"type":"object"},"read_only":true}"#,
        ),
        (
            "register_tool authority",
            ExtFrame::RegisterTool(RegisterToolFromExt {
                name: "web_fetch".into(),
                description: String::new(),
                schema: raw(r#"{"type":"object"}"#),
                read_only: false,
                authority: "network-read".into(),
                essential: false,
            }),
            r#"{"type":"register_tool","name":"web_fetch","schema":{"type":"object"},"authority":"network-read"}"#,
        ),
        (
            "register_context",
            ExtFrame::RegisterContext(RegisterContextFromExt {
                text: "keep one task active".into(),
            }),
            r#"{"type":"register_context","text":"keep one task active"}"#,
        ),
        (
            "subscribe",
            ExtFrame::Subscribe(SubscribeFromExt {
                events: vec!["turn_end".into()],
                intercept: vec!["tool_call".into()],
            }),
            r#"{"type":"subscribe","events":["turn_end"],"intercept":["tool_call"]}"#,
        ),
        ("ready", ExtFrame::Ready, r#"{"type":"ready"}"#),
    ];
    assert_cases(cases);
}

#[test]
fn golden_encode_session_traffic() {
    let cases: Vec<(&str, ExtFrame, &str)> = vec![
        (
            "refresh_context",
            ExtFrame::RefreshContext(RefreshContextFromExt {
                text: "project notes".into(),
            }),
            r#"{"type":"refresh_context","text":"project notes"}"#,
        ),
        (
            "host_tool_call",
            ExtFrame::HostToolCall(HostToolCallFromExt {
                id: "c1".into(),
                name: "read".into(),
                args: raw(r#"{"path":"x"}"#),
                silent: true,
            }),
            r#"{"type":"host_tool_call","id":"c1","name":"read","args":{"path":"x"},"silent":true}"#,
        ),
        (
            "list_sessions",
            ExtFrame::ListSessions(ListSessionsFromExt {
                id: "s1".into(),
                project_id: "proj".into(),
            }),
            r#"{"type":"list_sessions","id":"s1","project_id":"proj"}"#,
        ),
        (
            "read_session",
            ExtFrame::ReadSession(ReadSessionFromExt {
                id: "s2".into(),
                session_id: "abc".into(),
            }),
            r#"{"type":"read_session","id":"s2","session_id":"abc"}"#,
        ),
        (
            "command_response",
            ExtFrame::CommandResponse(CommandResponseFromExt {
                id: "1".into(),
                action: "display".into(),
                display: "done".into(),
                ..Default::default()
            }),
            r#"{"type":"command_response","id":"1","action":"display","display":"done"}"#,
        ),
        (
            "tool_result",
            ExtFrame::ToolResult(ToolResultFromExt {
                id: "2".into(),
                content: vec![ContentBlock::text("hit")],
                is_error: false,
            }),
            r#"{"type":"tool_result","id":"2","content":[{"type":"text","text":"hit"}]}"#,
        ),
        (
            "event_intercept_response",
            ExtFrame::EventInterceptResponse(EventInterceptResponseFromExt {
                id: "3".into(),
                block: true,
                reason: "nope".into(),
                ..Default::default()
            }),
            r#"{"type":"event_intercept_response","id":"3","block":true,"reason":"nope"}"#,
        ),
        (
            "notify",
            ExtFrame::Notify(NotifyFromExt {
                level: "warn".into(),
                message: "careful".into(),
            }),
            r#"{"type":"notify","level":"warn","message":"careful"}"#,
        ),
        (
            "context_card",
            ExtFrame::ContextCard(ContextCardFromExt {
                id: "tasks".into(),
                label: "Tasks".into(),
                text: "active foo".into(),
                priority: 1,
                blocking: false,
            }),
            r#"{"type":"context_card","id":"tasks","label":"Tasks","text":"active foo","priority":1}"#,
        ),
        (
            "context_card minimal",
            ExtFrame::ContextCard(ContextCardFromExt {
                id: "tasks".into(),
                text: "active foo".into(),
                ..Default::default()
            }),
            r#"{"type":"context_card","id":"tasks","text":"active foo"}"#,
        ),
        (
            "context_card blocking",
            ExtFrame::ContextCard(ContextCardFromExt {
                id: "tasks".into(),
                text: "active foo".into(),
                blocking: true,
                ..Default::default()
            }),
            r#"{"type":"context_card","id":"tasks","text":"active foo","blocking":true}"#,
        ),
        (
            "context_card_clear",
            ExtFrame::ContextCardClear(ContextCardClearFromExt { id: "tasks".into() }),
            r#"{"type":"context_card_clear","id":"tasks"}"#,
        ),
        (
            "status_segment",
            ExtFrame::StatusSegment(StatusSegmentFromExt {
                id: "tasks".into(),
                text: "▸ patch (1/4)".into(),
            }),
            r#"{"type":"status_segment","id":"tasks","text":"▸ patch (1/4)"}"#,
        ),
        (
            "shutdown_ack",
            ExtFrame::ShutdownAck,
            r#"{"type":"shutdown_ack"}"#,
        ),
    ];
    assert_cases(cases);
}

#[test]
fn golden_encode_connector_role() {
    let cases: Vec<(&str, ExtFrame, &str)> = vec![
        (
            "register_connector",
            ExtFrame::RegisterConnector,
            r#"{"type":"register_connector"}"#,
        ),
        (
            "chat envelope",
            ExtFrame::Chat(ChatFrame {
                id: "s1".into(),
                frame: raw(r#"{"type":"connect"}"#),
            }),
            r#"{"type":"chat","id":"s1","frame":{"type":"connect"}}"#,
        ),
        (
            "chat_down clean",
            ExtFrame::ChatDown(ChatDownFromExt {
                id: "s1".into(),
                error: String::new(),
            }),
            r#"{"type":"chat_down","id":"s1"}"#,
        ),
        (
            "chat_down error",
            ExtFrame::ChatDown(ChatDownFromExt {
                id: "s1".into(),
                error: "auth revoked".into(),
            }),
            r#"{"type":"chat_down","id":"s1","error":"auth revoked"}"#,
        ),
    ];
    assert_cases(cases);
}

/// The inner connproto frame must survive the chat envelope byte-exact —
/// the tunnel's whole contract (key order, spacing, everything).
#[test]
fn chat_envelope_passes_inner_frames_through_verbatim() {
    let inner = r#"{"type":"message","id":"m1","chat_id":"c9","text":"hi <b>&</b>"}"#;
    let frame = ExtFrame::Chat(ChatFrame {
        id: "s1".into(),
        frame: raw(inner),
    });
    let encoded = encode(&frame);
    assert!(encoded.contains(inner), "inner frame perturbed: {encoded}");
}

fn assert_cases(cases: Vec<(&str, ExtFrame, &str)>) {
    for (name, frame, want) in cases {
        assert_eq!(encode(&frame), want, "frame bytes drifted: {name}");
    }
}

// ---------------------------------------------------------------------------
// host → extension: decode
// ---------------------------------------------------------------------------

#[test]
fn golden_decode_hello_ack() {
    let HostFrame::HelloAck(ack) = parse(
        r#"{"type":"hello_ack","protocol_version":1,"zot_version":"1.2.3","provider":"anthropic","model":"claude-sonnet-4-5","cwd":"/work","extension_dir":"/x","data_dir":"/x"}"#,
    ) else {
        panic!("expected hello_ack");
    };
    assert_eq!(ack.protocol_version, 1);
    assert_eq!(ack.zot_version, "1.2.3");
    assert_eq!(ack.host_version(), "1.2.3", "zot_version fallback");
    assert_eq!(ack.provider, "anthropic");
    assert_eq!(ack.cwd, "/work");
    assert_eq!(ack.extension_dir, "/x");
    assert_eq!(ack.data_dir, "/x");

    // Both naming eras: terva_version rides alongside and wins.
    let HostFrame::HelloAck(ack) = parse(
        r#"{"type":"hello_ack","protocol_version":1,"zot_version":"1.2.3","terva_version":"1.2.4","provider":"anthropic","model":"m","cwd":"/work"}"#,
    ) else {
        panic!("expected hello_ack");
    };
    assert_eq!(ack.host_version(), "1.2.4");

    // TestGoldenDecode: unknown fields from a newer host must not break us.
    let HostFrame::HelloAck(ack) = parse(
        r#"{"type":"hello_ack","protocol_version":1,"zot_version":"0.9","provider":"openai","model":"m","cwd":"/w","future_field":42}"#,
    ) else {
        panic!("expected hello_ack");
    };
    assert_eq!(ack.zot_version, "0.9");
    assert_eq!(ack.terva_version, "");
    assert_eq!(ack.provider, "openai");
}

#[test]
fn golden_decode_commands_and_events() {
    let HostFrame::CommandInvoked(cmd) =
        parse(r#"{"type":"command_invoked","id":"1","name":"deploy","args":"prod"}"#)
    else {
        panic!("expected command_invoked");
    };
    assert_eq!(
        (cmd.id.as_str(), cmd.name.as_str(), cmd.args.as_str()),
        ("1", "deploy", "prod")
    );

    let HostFrame::ToolCall(call) =
        parse(r#"{"type":"tool_call","id":"2","name":"lookup","args":{"q":"x"}}"#)
    else {
        panic!("expected tool_call");
    };
    assert_eq!(call.id, "2");
    assert_eq!(call.name, "lookup");
    assert_eq!(
        call.args.expect("args").get(),
        r#"{"q":"x"}"#,
        "args byte-exact"
    );

    let HostFrame::Event(ev) = parse(
        r#"{"type":"event","event":"tool_call","tool_id":"t1","tool_name":"bash","tool_args":{}}"#,
    ) else {
        panic!("expected event");
    };
    assert_eq!(ev.event, "tool_call");
    assert_eq!(ev.tool_name, "bash");

    // protocol 2: session identity rides on session_start.
    let HostFrame::Event(ev) = parse(
        r#"{"type":"event","event":"session_start","session_id":"s-1","session_path":"/p.tervasession","session_title":"My Session"}"#,
    ) else {
        panic!("expected event");
    };
    assert_eq!(ev.event, "session_start");
    assert_eq!(ev.session_id, "s-1");
    assert_eq!(ev.session_path, "/p.tervasession");
    assert_eq!(ev.session_title, "My Session");
}

#[test]
fn golden_decode_session_reads() {
    let HostFrame::SessionList(list) = parse(
        r#"{"type":"session_list","id":"s1","sessions":[{"session_id":"abc","title":"hi","messages":3,"mtime":42}]}"#,
    ) else {
        panic!("expected session_list");
    };
    assert_eq!(list.id, "s1");
    assert_eq!(list.sessions.len(), 1);
    assert_eq!(list.sessions[0].session_id, "abc");
    assert_eq!(list.sessions[0].messages, 3);
    assert_eq!(list.sessions[0].mod_time, 42, "the wire key is mtime");

    let HostFrame::SessionData(data) =
        parse(r#"{"type":"session_data","id":"s2","messages":[{"role":"user","text":"hi"}]}"#)
    else {
        panic!("expected session_data");
    };
    assert_eq!(data.messages[0].role, "user");
    assert!(!data.not_found);

    let HostFrame::HostToolResult(result) =
        parse(r#"{"type":"host_tool_result","id":"c1","content":[{"type":"text","text":"ok"}]}"#)
    else {
        panic!("expected host_tool_result");
    };
    assert_eq!(result.id, "c1");
    assert_eq!(result.content[0].text, "ok");
    assert!(!result.is_error);
}

#[test]
fn golden_decode_panels_and_lifecycle() {
    let HostFrame::PanelKey(key) =
        parse(r#"{"type":"panel_key","panel_id":"p1","key":"rune","text":"y"}"#)
    else {
        panic!("expected panel_key");
    };
    assert_eq!(
        (key.panel_id.as_str(), key.key.as_str(), key.text.as_str()),
        ("p1", "rune", "y")
    );

    assert!(matches!(
        parse(r#"{"type":"shutdown"}"#),
        HostFrame::Shutdown
    ));
}

#[test]
fn golden_decode_connector_role() {
    let HostFrame::ChatOpen(open) = parse(r#"{"type":"chat_open","id":"s1"}"#) else {
        panic!("expected chat_open");
    };
    assert_eq!(open.id, "s1");

    let HostFrame::Chat(chat) = parse(r#"{"type":"chat","id":"s1","frame":{"type":"connect"}}"#)
    else {
        panic!("expected chat");
    };
    assert_eq!(chat.id, "s1");
    assert_eq!(
        chat.frame.get(),
        r#"{"type":"connect"}"#,
        "inner frame byte-exact"
    );

    let HostFrame::ChatClose(close) = parse(r#"{"type":"chat_close","id":"s1"}"#) else {
        panic!("expected chat_close");
    };
    assert_eq!(close.id, "s1");
}

// ---------------------------------------------------------------------------
// Protocol 6: the extension secret verbs. Wire names and shapes source-
// verified against extproto.go @ e6d607ee (the Go golden table does not
// cover them). The requests carry NO scope field — the driver substitutes
// the calling extension's manifest name, so there is nothing to forge.
// ---------------------------------------------------------------------------

#[test]
fn golden_encode_secret_requests() {
    assert_cases(vec![
        (
            "secret_set",
            ExtFrame::SecretSet(SecretSetFromExt {
                id: "q1".into(),
                key: "oauth_token".into(),
                value: "tok-123".into(),
            }),
            r#"{"type":"secret_set","id":"q1","key":"oauth_token","value":"tok-123"}"#,
        ),
        (
            // An empty value deletes host-side; the field still travels
            // (Go has no omitempty on Value).
            "secret_set empty value",
            ExtFrame::SecretSet(SecretSetFromExt {
                id: "q2".into(),
                key: "oauth_token".into(),
                value: String::new(),
            }),
            r#"{"type":"secret_set","id":"q2","key":"oauth_token","value":""}"#,
        ),
        (
            "secret_get",
            ExtFrame::SecretGet(SecretGetFromExt {
                id: "q3".into(),
                key: "oauth_token".into(),
            }),
            r#"{"type":"secret_get","id":"q3","key":"oauth_token"}"#,
        ),
        (
            "secret_delete",
            ExtFrame::SecretDelete(SecretDeleteFromExt {
                id: "q4".into(),
                key: "oauth_token".into(),
            }),
            r#"{"type":"secret_delete","id":"q4","key":"oauth_token"}"#,
        ),
        (
            "secret_list",
            ExtFrame::SecretList(SecretListFromExt { id: "q5".into() }),
            r#"{"type":"secret_list","id":"q5"}"#,
        ),
    ]);
}

#[test]
fn golden_decode_secret_replies() {
    let HostFrame::SecretValue(v) =
        parse(r#"{"type":"secret_value","id":"q3","found":true,"value":"tok-123"}"#)
    else {
        panic!("expected secret_value");
    };
    assert!(v.found);
    assert_eq!(v.value, "tok-123");
    assert!(v.error.is_empty());

    // Absent is not an error: found=false with the value omitted.
    let HostFrame::SecretValue(v) = parse(r#"{"type":"secret_value","id":"q3","found":false}"#)
    else {
        panic!("expected secret_value");
    };
    assert!(!v.found);
    assert!(v.value.is_empty());

    let HostFrame::SecretAck(a) = parse(r#"{"type":"secret_ack","id":"q1"}"#) else {
        panic!("expected secret_ack");
    };
    assert!(a.error.is_empty());
    let HostFrame::SecretAck(a) =
        parse(r#"{"type":"secret_ack","id":"q1","error":"no secret broker wired"}"#)
    else {
        panic!("expected secret_ack");
    };
    assert_eq!(a.error, "no secret broker wired");

    let HostFrame::SecretKeys(k) =
        parse(r#"{"type":"secret_keys","id":"q5","keys":["oauth_token","cursor"]}"#)
    else {
        panic!("expected secret_keys");
    };
    assert_eq!(k.keys, ["oauth_token", "cursor"]);
    // Go marshals a nil slice as null; decode must not choke.
    let HostFrame::SecretKeys(k) = parse(r#"{"type":"secret_keys","id":"q5","keys":null}"#) else {
        panic!("expected secret_keys");
    };
    assert!(k.keys.is_empty());
}
