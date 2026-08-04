//! The connector carrier, end to end: drives `Extension::run_on` as the
//! host would — a live duplex conversation, not a canned script — and
//! runs a real connproto session (the standalone connsdk engine) through
//! the `chat` envelope tunnel while the extension's tools keep working.
//!
//! The duplex harness exists because the engine runs on its own threads:
//! each expectation waits (bounded) for the next frame on the extension's
//! stdout, so the tests are deterministic without sleeps.
//!
//! The whole file is gated on the `carrier` feature — without it there is
//! no role to exercise, and the connector SDK this drives it through is
//! not even linked. `just ci` runs the suite both ways.
#![cfg(feature = "carrier")]

use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use terva_connproto::{Capabilities, ConnectedFromConn, HostFrame as ConnCommand, TypingFromHost};
use terva_connsdk::{CommandOk, ConnectError, FrameSink, Responder, Service, Session};
use terva_extsdk::{ConnectorRole, Extension, Tool, ToolResult};

/// A minimal in-memory connector service: fixed identity, `send` answers
/// with a fixed message id. Everything else is refused.
struct Loopback;

impl Service for Loopback {
    fn connect(
        &mut self,
        _session: &Session,
        _sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError> {
        Ok(ConnectedFromConn {
            id: "bot".into(),
            username: "loopback".into(),
        })
    }

    fn command(
        &mut self,
        command: ConnCommand,
        _session: &Session,
        _sink: &FrameSink,
        responder: Responder,
    ) {
        match command {
            ConnCommand::Send(_) => responder.ok(CommandOk {
                message_id: "m-1".into(),
                chat_id: String::new(),
            }),
            _ => responder.err("unsupported in loopback"),
        }
    }

    fn typing(&mut self, _typing: TypingFromHost, _session: &Session, _sink: &FrameSink) {}
}

fn bridge() -> Extension {
    Extension::new("bridge", "0.1.0")
        .tool(
            Tool::new("ping", "Answers pong", r#"{"type":"object"}"#),
            |_call, _host| ToolResult::text("pong"),
        )
        .connector(
            ConnectorRole {
                protocol_min: 1,
                protocol_max: 2,
                capabilities: Capabilities::default(),
            },
            || Ok(Loopback),
        )
}

// --- The duplex harness ------------------------------------------------

struct ChanRead {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for ChanRead {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0), // harness dropped its sender: EOF
            }
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct ChanWrite {
    tx: mpsc::Sender<Vec<u8>>,
}

impl Write for ChanWrite {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.tx
            .send(data.to_vec())
            .map_err(|_| io::Error::other("harness gone"))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The host's end of the wire: send frames in, expect frames out.
struct Wire {
    tx: mpsc::Sender<Vec<u8>>,
    rx: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    handle: thread::JoinHandle<io::Result<()>>,
}

impl Wire {
    fn start(ext: Extension) -> Wire {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let handle = thread::spawn(move || {
            ext.run_on(
                ChanRead {
                    rx: in_rx,
                    buf: Vec::new(),
                    pos: 0,
                },
                ChanWrite { tx: out_tx },
            )
        });
        Wire {
            tx: in_tx,
            rx: out_rx,
            pending: Vec::new(),
            handle,
        }
    }

    fn send(&self, frame: Value) {
        self.tx
            .send(format!("{frame}\n").into_bytes())
            .expect("extension still reading");
    }

    /// The next frame on the extension's stdout (bounded wait).
    fn next(&mut self) -> Value {
        loop {
            if let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=pos).collect();
                return serde_json::from_str(
                    std::str::from_utf8(&line[..line.len() - 1]).expect("utf8 wire"),
                )
                .expect("valid frame");
            }
            let chunk = self
                .rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a frame before the timeout");
            self.pending.extend_from_slice(&chunk);
        }
    }

    /// Skip frames until one matches; panics via `next`'s timeout if it
    /// never comes.
    fn until(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        loop {
            let frame = self.next();
            if pred(&frame) {
                return frame;
            }
        }
    }

    /// Drain the registration phase through `ready` and answer with a
    /// protocol-5 hello_ack.
    fn handshake(&mut self) {
        self.until(|f| f["type"] == "ready");
        self.send(json!({
            "type": "hello_ack", "protocol_version": 5,
            "terva_version": "1.2.3", "provider": "p", "model": "m", "cwd": "/w"
        }));
    }

    fn close(self) -> io::Result<()> {
        drop(self.tx);
        self.handle.join().expect("run_on does not panic")
    }
}

/// Wrap one inner connproto frame in a chat envelope.
fn chat(id: &str, inner: Value) -> Value {
    json!({"type": "chat", "id": id, "frame": inner})
}

// --- Tests -------------------------------------------------------------

#[test]
fn the_role_is_declared_in_the_registration_phase() {
    let mut wire = Wire::start(bridge());
    let types: Vec<String> = std::iter::from_fn(|| Some(wire.next()))
        .map(|f| f["type"].as_str().unwrap().to_string())
        .take_while(|t| t != "ready")
        .chain(std::iter::once("ready".to_string()))
        .take(5)
        .collect();
    assert_eq!(
        types,
        vec!["hello", "register_tool", "register_connector", "ready"],
        "the role rides the register phase, payload-free"
    );
    wire.send(json!({"type": "shutdown"}));
    assert_eq!(wire.next()["type"], "shutdown_ack");
    wire.close().expect("clean exit");
}

#[test]
fn a_connproto_session_runs_through_the_tunnel() {
    let mut wire = Wire::start(bridge());
    wire.handshake();

    // chat_open starts the engine; its first output is the inner hello.
    wire.send(json!({"type": "chat_open", "id": "s-1"}));
    let hello = wire.next();
    assert_eq!(hello["type"], "chat");
    assert_eq!(hello["id"], "s-1");
    assert_eq!(hello["frame"]["type"], "hello");
    assert_eq!(
        hello["frame"]["name"], "bridge",
        "identity is the extension's"
    );
    assert_eq!(hello["frame"]["version"], "0.1.0");
    assert_eq!(hello["frame"]["protocol_min"], 1);
    assert_eq!(hello["frame"]["protocol_max"], 2);

    // The inner handshake and a command round-trip, all through envelopes.
    wire.send(chat(
        "s-1",
        json!({"type": "hello_ack", "protocol": 2, "terva_version": "1.2.3", "data_dir": "/dd"}),
    ));
    wire.send(chat("s-1", json!({"type": "connect"})));
    let connected = wire.next();
    assert_eq!(connected["frame"]["type"], "connected");
    assert_eq!(connected["frame"]["id"], "bot");
    assert_eq!(connected["frame"]["username"], "loopback");

    wire.send(chat(
        "s-1",
        json!({"type": "send", "id": "c-1", "chat_id": "room", "text": "hi"}),
    ));
    let result = wire.next();
    assert_eq!(result["id"], "s-1", "envelope carries the session id");
    assert_eq!(result["frame"]["type"], "result");
    assert_eq!(result["frame"]["id"], "c-1");
    assert_eq!(result["frame"]["message_id"], "m-1");

    // Composition: a tool_call is served while the session is live.
    wire.send(json!({"type": "tool_call", "id": "t-1", "name": "ping", "args": {}}));
    let pong = wire.next();
    assert_eq!(pong["type"], "tool_result");
    assert_eq!(pong["id"], "t-1");
    assert_eq!(pong["content"][0]["text"], "pong");

    // chat_close unwinds the engine; chat_down confirms, orderly (no
    // error), and arrives after the engine's last frame.
    wire.send(json!({"type": "chat_close", "id": "s-1"}));
    let down = wire.next();
    assert_eq!(down["type"], "chat_down");
    assert_eq!(down["id"], "s-1");
    assert_eq!(down["error"], Value::Null, "orderly end carries no error");

    // The process lives on: tools still answer after the session ended.
    wire.send(json!({"type": "tool_call", "id": "t-2", "name": "ping", "args": {}}));
    assert_eq!(wire.next()["id"], "t-2");

    wire.send(json!({"type": "shutdown"}));
    assert_eq!(wire.next()["type"], "shutdown_ack");
    wire.close().expect("clean exit");
}

#[test]
fn without_a_declared_connector_chat_open_answers_chat_down() {
    let ext = Extension::new("plain", "0.1.0")
        .tool(Tool::new("noop", "d", r#"{"type":"object"}"#), |_c, _h| {
            ToolResult::text("ok")
        });
    let mut wire = Wire::start(ext);
    wire.handshake();
    wire.send(json!({"type": "chat_open", "id": "s-9"}));
    let down = wire.next();
    assert_eq!(down["type"], "chat_down");
    assert_eq!(down["id"], "s-9");
    assert!(
        down["error"]
            .as_str()
            .unwrap()
            .contains("does not provide a connector"),
        "got: {down}"
    );
    wire.send(json!({"type": "shutdown"}));
    assert_eq!(wire.next()["type"], "shutdown_ack");
    wire.close().expect("clean exit");
}

#[test]
fn a_factory_error_fails_the_session_with_a_reason() {
    let ext = Extension::new("broken", "0.1.0").connector(
        ConnectorRole {
            protocol_min: 1,
            protocol_max: 2,
            capabilities: Capabilities::default(),
        },
        || Err::<Loopback, String>("no credentials configured".into()),
    );
    let mut wire = Wire::start(ext);
    wire.handshake();
    wire.send(json!({"type": "chat_open", "id": "s-2"}));
    let down = wire.next();
    assert_eq!(down["type"], "chat_down");
    assert_eq!(down["id"], "s-2");
    assert_eq!(down["error"], "no credentials configured");
    wire.send(json!({"type": "shutdown"}));
    assert_eq!(wire.next()["type"], "shutdown_ack");
    wire.close().expect("clean exit");
}

#[test]
fn a_new_chat_open_displaces_the_stale_session() {
    let mut wire = Wire::start(bridge());
    wire.handshake();

    wire.send(json!({"type": "chat_open", "id": "s-1"}));
    let first = wire.next();
    assert_eq!(first["id"], "s-1");
    assert_eq!(first["frame"]["type"], "hello");

    // Last-open-wins: s-1 goes down (stale, with its own id), s-2 comes
    // up. The two arrive from different threads, so accept either order.
    wire.send(json!({"type": "chat_open", "id": "s-2"}));
    let (mut saw_down, mut saw_hello) = (false, false);
    while !(saw_down && saw_hello) {
        let frame = wire.next();
        match frame["type"].as_str().unwrap() {
            "chat_down" => {
                assert_eq!(frame["id"], "s-1", "only the stale session goes down");
                saw_down = true;
            }
            "chat" => {
                assert_eq!(frame["id"], "s-2");
                assert_eq!(frame["frame"]["type"], "hello");
                saw_hello = true;
            }
            other => panic!("unexpected {other} frame: {frame}"),
        }
    }

    // A straggler for the displaced session is dropped, not fed to the
    // live engine: s-2 still completes its own handshake cleanly.
    wire.send(chat("s-1", json!({"type": "connect"})));
    wire.send(chat(
        "s-2",
        json!({"type": "hello_ack", "protocol": 2, "terva_version": "1.2.3", "data_dir": "/dd"}),
    ));
    wire.send(chat("s-2", json!({"type": "connect"})));
    let connected = wire.next();
    assert_eq!(connected["id"], "s-2");
    assert_eq!(connected["frame"]["type"], "connected");

    wire.send(json!({"type": "chat_close", "id": "s-2"}));
    let down = wire.until(|f| f["type"] == "chat_down");
    assert_eq!(down["id"], "s-2");
    assert_eq!(down["error"], Value::Null);

    wire.send(json!({"type": "shutdown"}));
    assert_eq!(wire.next()["type"], "shutdown_ack");
    wire.close().expect("clean exit");
}
