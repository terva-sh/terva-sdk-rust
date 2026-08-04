//! The protocol-6 secret verbs, end to end: a tool handler BLOCKS on
//! `host.secret(..)` / `host.set_secret(..)` while the run loop keeps
//! pumping — the reply the handler waits for arrives through the loop it
//! must not be blocking. Same duplex harness as the carrier suite:
//! bounded waits, no sleeps.

use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use terva_extsdk::{Extension, Tool, ToolResult};

// --- The duplex harness (see tests/carrier.rs) -------------------------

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
                Err(_) => return Ok(0),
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

    fn until(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        loop {
            let frame = self.next();
            if pred(&frame) {
                return frame;
            }
        }
    }

    fn handshake(&mut self, protocol: i64) {
        self.until(|f| f["type"] == "ready");
        self.send(json!({
            "type": "hello_ack", "protocol_version": protocol,
            "terva_version": "1.2.3", "provider": "p", "model": "m", "cwd": "/w"
        }));
    }

    fn close(self) -> io::Result<()> {
        drop(self.tx);
        self.handle.join().expect("run_on does not panic")
    }
}

// --- Tests -------------------------------------------------------------

#[test]
fn a_handler_round_trips_secrets_mid_call() {
    let ext = Extension::new("vault", "0.1.0").min_protocol(6).tool(
        Tool::new("login", "Stores then reads back", r#"{"type":"object"}"#),
        |_call, host| {
            host.set_secret("token", "t-1").expect("set");
            match host.secret("token").expect("get") {
                Some(v) => ToolResult::text(v),
                None => ToolResult::error("stored value missing"),
            }
        },
    );
    let mut wire = Wire::start(ext);
    wire.handshake(6);

    wire.send(json!({"type":"tool_call","id":"c1","name":"login","args":{}}));
    let set = wire.next();
    assert_eq!(set["type"], "secret_set", "{set}");
    assert_eq!(set["key"], "token");
    assert_eq!(set["value"], "t-1");
    let set_id = set["id"].as_str().unwrap().to_string();
    wire.send(json!({"type":"secret_ack","id":set_id}));

    let get = wire.next();
    assert_eq!(get["type"], "secret_get", "{get}");
    assert_eq!(get["key"], "token");
    let get_id = get["id"].as_str().unwrap().to_string();
    assert_ne!(get_id, set_id, "request ids must be distinct");
    wire.send(json!({"type":"secret_value","id":get_id,"found":true,"value":"t-1"}));

    let result = wire.next();
    assert_eq!(result["type"], "tool_result");
    assert_eq!(result["id"], "c1");
    assert_ne!(result["is_error"], true, "{result}");
    assert_eq!(result["content"][0]["text"], "t-1");

    wire.send(json!({"type":"shutdown"}));
    wire.until(|f| f["type"] == "shutdown_ack");
    wire.close().unwrap();
}

#[test]
fn absent_secrets_and_key_listings_have_go_semantics() {
    let ext = Extension::new("vault", "0.1.0").min_protocol(6).tool(
        Tool::new(
            "peek",
            "Reads an unset key and lists",
            r#"{"type":"object"}"#,
        ),
        |_call, host| {
            // Absent is Ok(None), NOT an error — the normal first-run path.
            let absent = host.secret("never-stored").expect("absent is not an error");
            assert!(absent.is_none());
            let keys = host.secret_keys().expect("list");
            ToolResult::text(keys.join(","))
        },
    );
    let mut wire = Wire::start(ext);
    wire.handshake(6);

    wire.send(json!({"type":"tool_call","id":"c1","name":"peek","args":{}}));
    let get = wire.next();
    assert_eq!(get["type"], "secret_get");
    wire.send(json!({"type":"secret_value","id":get["id"],"found":false}));
    let list = wire.next();
    assert_eq!(list["type"], "secret_list");
    wire.send(json!({"type":"secret_keys","id":list["id"],"keys":["a","b"]}));

    let result = wire.next();
    assert_eq!(result["content"][0]["text"], "a,b");

    wire.send(json!({"type":"shutdown"}));
    wire.until(|f| f["type"] == "shutdown_ack");
    wire.close().unwrap();
}

#[test]
fn a_protocol_5_host_fails_fast_instead_of_hanging() {
    let ext = Extension::new("vault", "0.1.0").tool(
        Tool::new("login", "Tries the secret verbs", r#"{"type":"object"}"#),
        |_call, host| match host.secret("token") {
            Err(err) => ToolResult::error(err.to_string()),
            Ok(_) => ToolResult::error("a v5 host must not serve secrets"),
        },
    );
    let mut wire = Wire::start(ext);
    wire.handshake(5);

    wire.send(json!({"type":"tool_call","id":"c1","name":"login","args":{}}));
    // Fails fast: the NEXT frame is the tool_result — no secret_get ever
    // reaches the wire, and nothing waits out a 30 s timeout.
    let result = wire.next();
    assert_eq!(result["type"], "tool_result", "{result}");
    assert_eq!(result["is_error"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("protocol 5"), "{text}");
    assert!(text.contains("min_protocol(6)"), "{text}");

    wire.send(json!({"type":"shutdown"}));
    wire.until(|f| f["type"] == "shutdown_ack");
    wire.close().unwrap();
}

#[test]
fn shutdown_drains_the_in_flight_call_and_the_loop_keeps_routing() {
    let ext = Extension::new("vault", "0.1.0").min_protocol(6).tool(
        Tool::new("slow", "Blocks on a secret read", r#"{"type":"object"}"#),
        |_call, host| match host.secret("token").expect("get") {
            Some(v) => ToolResult::text(v),
            None => ToolResult::error("missing"),
        },
    );
    let mut wire = Wire::start(ext);
    wire.handshake(6);

    // The handler blocks on its secret_get; shutdown arrives while the
    // call is in flight. The loop must keep routing (the reply comes
    // AFTER shutdown), answer the call, and only then ack.
    wire.send(json!({"type":"tool_call","id":"c1","name":"slow","args":{}}));
    let get = wire.next();
    assert_eq!(get["type"], "secret_get");
    wire.send(json!({"type":"shutdown"}));
    wire.send(json!({"type":"secret_value","id":get["id"],"found":true,"value":"t-9"}));

    let result = wire.next();
    assert_eq!(result["type"], "tool_result", "result before ack: {result}");
    assert_eq!(result["id"], "c1");
    assert_eq!(result["content"][0]["text"], "t-9");
    let ack = wire.next();
    assert_eq!(ack["type"], "shutdown_ack", "{ack}");
    wire.close().unwrap();
}

#[test]
fn the_loop_processes_events_while_a_handler_is_blocked() {
    let ext = Extension::new("vault", "0.1.0").min_protocol(6).tool(
        Tool::new(
            "cwd",
            "Reports the snapshot cwd after a secret read",
            r#"{"type":"object"}"#,
        ),
        |_call, host| {
            let _ = host.secret("k").expect("get");
            ToolResult::text(host.cwd().unwrap().display().to_string())
        },
    );
    let mut wire = Wire::start(ext);
    wire.handshake(6);

    // First call dispatches with cwd=/w, then blocks on its secret_get.
    wire.send(json!({"type":"tool_call","id":"c1","name":"cwd","args":{}}));
    let get = wire.next();
    assert_eq!(get["type"], "secret_get");
    // While it is blocked, a session_start moves the cwd — processed by
    // the loop immediately, proving it is not stuck behind the handler.
    wire.send(json!({"type":"event","event":"session_start","cwd":"/moved"}));
    wire.send(json!({"type":"secret_value","id":get["id"],"found":false}));
    let r1 = wire.next();
    assert_eq!(
        r1["content"][0]["text"], "/w",
        "the first call keeps its dispatch-time snapshot: {r1}"
    );

    // The next call sees the moved cwd.
    wire.send(json!({"type":"tool_call","id":"c2","name":"cwd","args":{}}));
    let get = wire.next();
    wire.send(json!({"type":"secret_value","id":get["id"],"found":false}));
    let r2 = wire.next();
    assert_eq!(r2["content"][0]["text"], "/moved", "{r2}");

    wire.send(json!({"type":"shutdown"}));
    wire.until(|f| f["type"] == "shutdown_ack");
    wire.close().unwrap();
}
