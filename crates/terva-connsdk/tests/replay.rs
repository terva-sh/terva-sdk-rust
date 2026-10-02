//! Byte-exact replay of the host conversation from terva's
//! `packages/agent/chat/extconn/loop_e2e_test.go` — the P1 exit criterion.
//!
//! That test's sh connector speaks protocol 1 through the extension tunnel;
//! the connproto conversation inside it is hello → hello_ack → connect →
//! connected → message → send → result → shutdown. We replay the same shape
//! at protocol 2 (this connector's floor) against `serve_on` and assert the
//! connector side of the wire byte-for-byte.

use std::io::{Cursor, Write};
use std::sync::{Arc, Mutex};

use terva_connproto::{Capabilities, ConnFrame, ConnectedFromConn, HostFrame, MessageFromConn};
use terva_connsdk::{
    serve_on, CommandOk, ConnectError, FrameSink, Responder, ServeConfig, Service, Session,
};

/// Captures everything the writer thread emits so the test can assert bytes
/// after `serve_on` returns (the writer is joined by then — no race).
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl SharedBuf {
    fn contents(&self) -> Vec<u8> {
        self.0.lock().unwrap().clone()
    }
}

impl Write for SharedBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn config() -> ServeConfig {
    ServeConfig {
        name: "loopback".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol_min: 2,
        protocol_max: 2,
        capabilities: Capabilities::default(),
        secrets: None,
    }
}

const HELLO_ACK: &str = r#"{"type":"hello_ack","protocol":2,"terva_version":"0.131.1","data_dir":"/tmp/e2e/data","capabilities":{"features":["message_ids","chat_kinds","asks","entities","chat_membership","edits_in","deletes_in","reactions_in","attachment_kinds"]}}"#;

struct ParentService;

impl Service for ParentService {
    fn connect(&mut self, _: &Session, _: &FrameSink) -> Result<ConnectedFromConn, ConnectError> {
        Ok(ConnectedFromConn::default())
    }

    fn on_connected(&mut self, _: &Session, sink: &FrameSink) {
        sink.send(ConnFrame::Message(MessageFromConn {
            chat_id: "opaque-thread".into(),
            chat_kind: "thread".into(),
            parent_chat_id: "room".into(),
            parent_chat_kind: "dm".into(),
            user_id: "owner".into(),
            ..Default::default()
        }));
    }

    fn command(&mut self, _: HostFrame, _: &Session, _: &FrameSink, responder: Responder) {
        responder.err("unexpected command");
    }
}

#[test]
fn parent_context_requires_both_feature_declarations_and_protocol_two() {
    for (protocol, connector, host) in [
        (2, true, true),
        (2, true, false),
        (2, false, true),
        (1, true, true),
    ] {
        let mut cfg = config();
        cfg.protocol_min = 1;
        if connector {
            cfg.capabilities.features.push("chat_parents".into());
        }
        let features = if host { vec!["chat_parents"] } else { vec![] };
        let ack = serde_json::json!({"type":"hello_ack", "protocol":protocol, "capabilities":{"features": features}});
        let script = format!("{ack}\n{{\"type\":\"connect\"}}\n{{\"type\":\"shutdown\"}}\n");
        let out = SharedBuf::default();
        serve_on(
            Cursor::new(script.into_bytes()),
            out.clone(),
            &cfg,
            ParentService,
        )
        .unwrap();
        let frames: Vec<serde_json::Value> = String::from_utf8(out.contents())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let message = frames
            .iter()
            .find(|f| f["type"] == "message")
            .expect("positive control message");
        assert_eq!(message["chat_id"], "opaque-thread");
        if protocol == 2 && connector && host {
            assert_eq!(message["parent_chat_id"], "room");
            assert_eq!(message["parent_chat_kind"], "dm");
        } else {
            assert!(message.get("parent_chat_id").is_none());
            assert!(message.get("parent_chat_kind").is_none());
        }
    }
}

/// The e2e-loop connector re-implemented on our Service trait: connects as
/// bot/bot, delivers one inbound message once connected, acks every send.
struct LoopService;

impl Service for LoopService {
    fn connect(
        &mut self,
        session: &Session,
        _sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError> {
        assert_eq!(session.protocol, 2);
        assert_eq!(session.data_dir, "/tmp/e2e/data");
        assert!(session.host_consumes("asks"));
        assert!(!session.host_consumes("edits_out"));
        Ok(ConnectedFromConn {
            id: "bot".into(),
            username: "bot".into(),
        })
    }

    fn on_connected(&mut self, _session: &Session, sink: &FrameSink) {
        sink.send(ConnFrame::Message(MessageFromConn {
            chat_id: "c1".into(),
            user_id: "u1".into(),
            username: "drew".into(),
            text: "hello agent".into(),
            ..Default::default()
        }));
    }

    fn command(
        &mut self,
        command: HostFrame,
        _session: &Session,
        _sink: &FrameSink,
        responder: Responder,
    ) {
        match command {
            HostFrame::Send(send) => {
                assert_eq!(send.chat_id, "c1");
                assert_eq!(send.text, "scripted-reply");
                responder.ok(CommandOk::default());
            }
            other => responder.err(format!("unexpected command in replay: {other:?}")),
        }
    }
}

#[test]
fn replays_the_loop_e2e_transcript_byte_for_byte() {
    let script = format!(
        "{HELLO_ACK}\n{connect}\n{send}\n{shutdown}\n",
        connect = r#"{"type":"connect"}"#,
        send = r#"{"type":"send","id":"143022123456-1","chat_id":"c1","text":"scripted-reply"}"#,
        shutdown = r#"{"type":"shutdown"}"#,
    );
    let output = SharedBuf::default();

    serve_on(
        Cursor::new(script.into_bytes()),
        output.clone(),
        &config(),
        LoopService,
    )
    .expect("serve exits cleanly on shutdown");

    let want = format!(
        concat!(
            r#"{{"type":"hello","name":"loopback","version":"{version}","protocol_min":2,"protocol_max":2,"capabilities":{{}}}}"#,
            "\n",
            r#"{{"type":"connected","id":"bot","username":"bot"}}"#,
            "\n",
            r#"{{"type":"message","chat_id":"c1","user_id":"u1","username":"drew","text":"hello agent"}}"#,
            "\n",
            r#"{{"type":"result","id":"143022123456-1"}}"#,
            "\n",
        ),
        version = env!("CARGO_PKG_VERSION"),
    );
    assert_eq!(
        String::from_utf8(output.contents()).expect("utf8 wire"),
        want
    );
}

/// The connect state machine: a failed connect leaves us disconnected (the
/// host may retry), a successful one is cached and re-answered idempotently
/// WITHOUT restarting inbound delivery.
struct FlakyService {
    connect_attempts: u32,
    deliveries: Arc<Mutex<u32>>,
}

impl Service for FlakyService {
    fn connect(
        &mut self,
        _session: &Session,
        _sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError> {
        self.connect_attempts += 1;
        if self.connect_attempts == 1 {
            Err(ConnectError::Permanent("bad token".into()))
        } else {
            Ok(ConnectedFromConn {
                id: "bot".into(),
                username: "bot".into(),
            })
        }
    }

    fn on_connected(&mut self, _session: &Session, _sink: &FrameSink) {
        *self.deliveries.lock().unwrap() += 1;
    }

    fn command(
        &mut self,
        _command: HostFrame,
        _session: &Session,
        _sink: &FrameSink,
        responder: Responder,
    ) {
        responder.err("unused");
    }
}

#[test]
fn connect_error_then_retry_then_idempotent_reconnect() {
    let script = format!(
        "{HELLO_ACK}\n{c}\n{c}\n{c}\n{shutdown}\n",
        c = r#"{"type":"connect"}"#,
        shutdown = r#"{"type":"shutdown"}"#,
    );
    let output = SharedBuf::default();
    let deliveries = Arc::new(Mutex::new(0));

    serve_on(
        Cursor::new(script.into_bytes()),
        output.clone(),
        &config(),
        FlakyService {
            connect_attempts: 0,
            deliveries: deliveries.clone(),
        },
    )
    .expect("clean shutdown");

    let out = String::from_utf8(output.contents()).expect("utf8 wire");
    let lines: Vec<&str> = out.lines().skip(1).collect(); // skip hello
    assert_eq!(
        lines,
        vec![
            r#"{"type":"connect_error","error":"bad token"}"#,
            r#"{"type":"connected","id":"bot","username":"bot"}"#,
            r#"{"type":"connected","id":"bot","username":"bot"}"#,
        ]
    );
    assert_eq!(
        *deliveries.lock().unwrap(),
        1,
        "on_connected must fire once — a cached re-answer must not restart delivery"
    );
}
