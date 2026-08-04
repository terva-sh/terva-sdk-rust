//! The connector carrier (extension protocol 5): one extension process
//! that is ALSO a chat connector, so its tools and its message stream
//! share state, credentials, and a live service connection.
//!
//! The author implements `terva_connsdk::Service` — the SAME trait a
//! standalone connector implements, so a connector moves between the two
//! packagings by swapping a few lines of `main` — and declares the role
//! with [`Extension::connector`](crate::Extension::connector). The
//! session itself is `terva_connsdk::serve_on`, the standalone SDK's
//! engine, running verbatim on its own thread; its connproto frames ride
//! the extension wire inside `chat` envelope frames. This module is only
//! the pump between the two.
//!
//! Mirrors `terva/packages/agent/ext/connector.go`:
//! - Sessions are serial (one live session; a new `chat_open` displaces
//!   a stale one) with host-minted ids; stale-session frames drop on
//!   both sides.
//! - Host→engine frames queue in a bounded channel so a busy engine
//!   (e.g. blocked in the transport's connect) never blocks the run
//!   loop — tool calls arrive on the same stdin. A blown backlog ends
//!   the session loudly rather than losing frames silently.
//! - `chat_down` is ordered AFTER the engine's last frame: `serve_on`
//!   joins its writer thread before returning, so every inner frame is
//!   already in the event channel when the exit path reports the end.
//!
//! Requirements beyond the code: the extension's manifest must declare
//! `"connector": true` (the host refuses the role at the wire
//! otherwise), and a chat consumer must select the extension by name —
//! merely being installed never makes it a message source. Echo-loop
//! hygiene is the service's job: never deliver a message the bot itself
//! sent.

use std::io::{self, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;
use std::thread;

use terva_connproto::Capabilities;
use terva_connsdk::{serve_on, ServeConfig, Service};

use crate::LoopEvent;

/// Bounds host→engine frames queued while the engine is busy. Matches
/// the Go SDK's `chatEngineBuffer`.
const CHAT_ENGINE_BUFFER: usize = 256;

/// The connector half's wire identity: the connproto version range and
/// capabilities the inner `hello` declares. Name and version reuse the
/// extension's own, exactly as the Go SDK does.
pub struct ConnectorRole {
    pub protocol_min: i64,
    pub protocol_max: i64,
    pub capabilities: Capabilities,
}

/// A per-session service factory: invoked lazily, once per chat session,
/// when a chat consumer selects this extension — declaring the role
/// costs nothing until it is used. An `Err` fails the session with a
/// `chat_down` carrying the reason.
pub(crate) type ServiceFactory = Box<dyn FnMut() -> Result<Box<dyn Service + Send>, String> + Send>;

/// The declared connector role, pending activation by `chat_open`.
pub(crate) struct ConnectorDecl {
    pub role: ConnectorRole,
    pub factory: ServiceFactory,
}

/// One live chat session: a connsdk engine on its own thread, fed
/// through a bounded channel. Dropping the sender is the (only) stop
/// signal — the engine's reader sees EOF, `serve_on` unwinds through
/// its normal teardown, and the exit path reports `ChatEnded`.
pub(crate) struct ChatEngine {
    pub id: String,
    tx: Option<mpsc::SyncSender<Vec<u8>>>,
}

impl ChatEngine {
    /// Feed one inner connproto frame to the engine. Returns `false`
    /// when the bounded backlog is full — the engine stopped consuming
    /// long enough that frames would go missing, so the caller ends the
    /// session loudly instead of blocking the run loop.
    pub fn feed(&mut self, inner: &str) -> bool {
        let Some(tx) = &self.tx else {
            return true; // already stopping: drop silently, like Go's closed pump
        };
        let mut line = inner.as_bytes().to_vec();
        line.push(b'\n');
        match tx.try_send(line) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => false,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                // Engine already gone; its ChatEnded is on the way.
                self.tx = None;
                true
            }
        }
    }

    /// Stop the input side (chat_close, displacement, run teardown).
    /// Idempotent; the engine drains its backlog, sees EOF, and its
    /// exit path sends the confirming `ChatEnded`.
    pub fn stop(&mut self) {
        self.tx = None;
    }
}

/// Start the connector engine for a new session. The engine dials and
/// receives on its own threads, so a slow service dial never blocks a
/// concurrent `tool_call` (the reentrancy case: a turn started by this
/// connector may call this same extension's tools mid-turn).
pub(crate) fn open(
    name: &str,
    version: &str,
    decl: &mut ConnectorDecl,
    id: String,
    events: mpsc::Sender<LoopEvent>,
) -> Result<ChatEngine, String> {
    let service = (decl.factory)()?;
    let config = ServeConfig {
        name: name.to_string(),
        version: version.to_string(),
        protocol_min: decl.role.protocol_min,
        protocol_max: decl.role.protocol_max,
        capabilities: decl.role.capabilities.clone(),
        // A carried connector is an extension: it lives in ext-data, is
        // spawned by the driver, and dies with it — the brokered secret
        // API (extension protocol 6) is its storage story, not a key of
        // its own. Only standalone connectors declare sealed state.
        secrets: None,
    };
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(CHAT_ENGINE_BUFFER);
    let engine_id = id.clone();
    thread::spawn(move || {
        let reader = ChannelReader {
            rx,
            buf: Vec::new(),
            pos: 0,
        };
        let writer = ChatWriter {
            id: engine_id.clone(),
            events: events.clone(),
            buf: Vec::new(),
        };
        // The engine is the standalone connector SDK's protocol loop,
        // verbatim. It returns Ok on an orderly end (input EOF after
        // chat_close/displacement, or an inner shutdown frame) and Err
        // when the transport died fatally; either way the session is
        // over, and ChatEnded → chat_down tells the host which it was.
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            serve_on(reader, writer, &config, service)
        }));
        let error = match outcome {
            Ok(Ok(())) => String::new(),
            Ok(Err(err)) => err.to_string(),
            Err(_) => "connector engine panicked (see the extension log)".to_string(),
        };
        let _ = events.send(LoopEvent::ChatEnded {
            id: engine_id,
            error,
        });
    });
    Ok(ChatEngine { id, tx: Some(tx) })
}

/// The engine's stdin: LF-framed lines fed by the run loop. A closed
/// channel is EOF — the connsdk contract's clean-shutdown signal.
struct ChannelReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(line) => {
                    self.buf = line;
                    self.pos = 0;
                }
                // Queued frames drain before the disconnect surfaces,
                // so a stop never loses frames already accepted.
                Err(_) => return Ok(0),
            }
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The engine's stdout: each LF-framed inner frame becomes a ChatOut
/// event for the run loop to wrap in a `chat` envelope — the run loop
/// stays the only writer on the extension wire.
struct ChatWriter {
    id: String,
    events: mpsc::Sender<LoopEvent>,
    buf: Vec<u8>,
}

impl Write for ChatWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.is_empty() {
                continue;
            }
            let event = LoopEvent::ChatOut {
                id: self.id.clone(),
                line,
            };
            if self.events.send(event).is_err() {
                // The run loop is gone; failing the write is what makes
                // the engine's own writer thread report fatal and the
                // engine unwind.
                return Err(io::Error::other("extension run loop gone"));
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
