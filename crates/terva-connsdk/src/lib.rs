//! The connsdk.Serve analog: handshake, negotiated-version state, command
//! dispatch, result correlation, shutdown.
//!
//! Wire discipline (mirrors `terva/packages/agent/connsdk/connsdk.go`):
//!
//! - A dedicated reader thread pumps stdin frames into an event channel so
//!   the serve loop can also react to transport death (writer failure now;
//!   the Matrix sync loop in phase 2) instead of sitting blocked on stdin.
//! - A single writer thread is the only code that ever touches stdout —
//!   deliveries, results, and warns from different threads would otherwise
//!   interleave bytes and corrupt the host's stream.
//! - Every id-carrying command gets exactly one `result`, even when the body
//!   failed to decode (we recover the id from the `{type, id}` envelope —
//!   the Go SDK silently drops these and the host burns its 30 s timeout).
//! - stdin EOF and `shutdown` are the same clean exit; a fatal transport
//!   error exits non-zero promptly so the host's restart budget applies.
//!
//! # Protocol compatibility
//!
//! Serves **connproto v1..2** (whatever range [`ServeConfig`] declares
//! within it; never declare a version terva-connproto does not mirror).
//! Host-side timing contract: `hello` reaches stdout within 3 s of spawn
//! (emitted before any service work) and `connect` answers within the
//! host's 30 s budget. The same engine serves both packagings: a
//! standalone connector process, or the extension carrier's chat tunnel
//! (terva-extsdk, extension protocol 5).

use std::io::{self, BufReader, Read, Write};
use std::sync::mpsc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;

use terva_connproto::{
    Capabilities, ConnFrame, ConnectErrorFromConn, ConnectedFromConn, HelloFromConn, HostFrame,
    ParsedHostFrame, ResultFromConn, SecretsDecl, TypingFromHost, WarnFromConn,
};
use terva_wire::{FrameReader, MAX_FRAME_BYTES};

pub mod sealed;
pub use sealed::SealedState;

/// What we declare in `hello`. Capabilities grow per PLAN.md phase — never
/// declare a feature ahead of its implementation.
pub struct ServeConfig {
    pub name: String,
    pub version: String,
    pub protocol_min: i64,
    pub protocol_max: i64,
    pub capabilities: Capabilities,
    /// When set, declares this connector's sealed state in the handshake, so
    /// the host can re-seal it during a key rotation without holding the
    /// connector's key. Set it to the same [`SealedState`] the connector
    /// loads and saves with. The handshake is the ONLY source the host
    /// trusts for a recipient: the state file is writable by anything that
    /// can write `$TERVA_HOME`, so reading it from there would turn write
    /// access into future read access.
    pub secrets: Option<SealedState>,
}

impl ServeConfig {
    /// The handshake declaration, or `None` when this connector keeps no
    /// sealed state or has not been configured yet. A connector with no key
    /// of its own has nothing to declare — announcing a recipient it does
    /// not have would register a component terva could never re-seal to.
    fn secrets_decl(&self) -> Option<SecretsDecl> {
        let s = self.secrets.as_ref()?;
        if s.paths.is_empty() {
            return None;
        }
        match s.recipient() {
            Ok(Some(recipient)) if !recipient.is_empty() => Some(SecretsDecl {
                recipient,
                paths: s.paths.clone(),
            }),
            _ => None,
        }
    }
}

/// The negotiated session, fixed by `hello_ack`.
#[derive(Debug, Clone, Default)]
pub struct Session {
    pub protocol: i64,
    /// `terva_version`, falling back to the frozen legacy `zot_version` key.
    pub host_version: String,
    /// Where inbound attachments must be staged; the host consumes them.
    pub data_dir: String,
    /// What the host consumes. Only emit an optional construct listed here.
    pub host_features: Vec<String>,
}

impl Session {
    pub fn host_consumes(&self, feature: &str) -> bool {
        self.host_features.iter().any(|f| f == feature)
    }
}

/// Successful command outcome; maps onto `result`'s optional fields.
#[derive(Debug, Clone, Default)]
pub struct CommandOk {
    pub message_id: String,
    /// Only `thread_start` sets this (the derived thread chat id).
    pub chat_id: String,
}

/// Why `connect` failed.
#[derive(Debug)]
pub enum ConnectError {
    /// Credentials/config are permanently broken (bad token, unconfigured):
    /// becomes `connect_error` — the host stops retrying. NEVER use this for
    /// transient network trouble.
    Permanent(String),
    /// The service cannot come up for a reason a respawn might cure
    /// (network down, homeserver unreachable): the process exits non-zero so
    /// the host's restart budget applies.
    Fatal(String),
}

/// The single-`result` guarantee for one command, as a value: exactly one of
/// `ok`/`err` may be called, and dropping an unanswered responder (a bug or a
/// panicked handler task) emits an error result so the host never waits out
/// its 30 s timeout.
pub struct Responder {
    // (command id, sink); taken on answer so Drop knows it was answered.
    inner: Option<(String, FrameSink)>,
}

impl Responder {
    /// Test-only: mint a responder outside the serve loop (which is the
    /// only production minting site — one per command).
    #[doc(hidden)]
    pub fn detached(id: impl Into<String>, sink: FrameSink) -> Self {
        Responder {
            inner: Some((id.into(), sink)),
        }
    }

    pub fn ok(mut self, ok: CommandOk) {
        let (id, sink) = self.inner.take().expect("responder answered once");
        sink.send(ConnFrame::Result(ResultFromConn {
            id,
            message_id: ok.message_id,
            chat_id: ok.chat_id,
            error: String::new(),
        }));
    }

    pub fn err(mut self, error: impl Into<String>) {
        let (id, sink) = self.inner.take().expect("responder answered once");
        let error = error.into();
        // The single choke point every failed command passes through — the
        // stderr log tells the failure story without grepping host logs.
        tracing::info!(command_id = %id, "command failed: {error}");
        sink.send(error_result(id, error));
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if let Some((id, sink)) = self.inner.take() {
            sink.send(error_result(
                id,
                "internal: command handler dropped without answering".into(),
            ));
        }
    }
}

/// The service behind the wire (a not-configured refusal, or the Matrix
/// client). The serve loop owns dispatch; the `Responder` owns the
/// exactly-one-`result` contract — handlers may answer synchronously or move
/// the responder into an async task and answer later.
pub trait Service {
    /// Answer `connect`. See [`ConnectError`] for the failure semantics.
    fn connect(
        &mut self,
        session: &Session,
        sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError>;

    /// Called once after `connected` is on the wire — start inbound delivery
    /// here (never from `connect`, or deliveries would precede `connected`).
    fn on_connected(&mut self, _session: &Session, _sink: &FrameSink) {}

    /// Handle one id-carrying command (`send`, `ask`, `edit`, …). Must not
    /// block the serve loop on network — spawn and answer via `responder`.
    fn command(
        &mut self,
        command: HostFrame,
        session: &Session,
        sink: &FrameSink,
        responder: Responder,
    );

    /// Fire-and-forget; no result is ever owed for typing. A connector
    /// that declared `typing_stop` also receives `active: Some(false)`
    /// here once after each reply — withdraw the indicator then.
    fn typing(&mut self, _typing: TypingFromHost, _session: &Session, _sink: &FrameSink) {}
}

/// Delegation so a boxed service (e.g. one minted by a factory, as the
/// extension carrier does per chat session) serves like a concrete one.
impl<S: Service + ?Sized> Service for Box<S> {
    fn connect(
        &mut self,
        session: &Session,
        sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError> {
        (**self).connect(session, sink)
    }

    fn on_connected(&mut self, session: &Session, sink: &FrameSink) {
        (**self).on_connected(session, sink)
    }

    fn command(
        &mut self,
        command: HostFrame,
        session: &Session,
        sink: &FrameSink,
        responder: Responder,
    ) {
        (**self).command(command, session, sink, responder)
    }

    fn typing(&mut self, typing: TypingFromHost, session: &Session, sink: &FrameSink) {
        (**self).typing(typing, session, sink)
    }
}

enum Event {
    Frame(Vec<u8>),
    /// Clean stdin EOF — a shutdown signal by contract.
    Eof,
    ReadError(io::Error),
    /// The wire (or, later, the service transport) died — exit non-zero.
    Fatal(String),
}

enum WriterMsg {
    Frame(Box<ConnFrame>),
    /// End-of-session sentinel from `serve_on`: everything queued before it
    /// is flushed, then the writer exits. This keeps exit prompt even if a
    /// leaked `FrameSink` clone (a stuck task, a reference cycle) never
    /// closes the channel.
    Close,
}

/// Cloneable handle for emitting frames; everything funnels into the single
/// writer thread, which serializes and applies the oversize guard.
#[derive(Clone)]
pub struct FrameSink {
    tx: mpsc::Sender<WriterMsg>,
    events: mpsc::Sender<Event>,
    chat_parents: Arc<AtomicBool>,
}

impl FrameSink {
    /// Queue a frame. A dead writer is not an error here — the serve loop
    /// learns of it through its own fatal event and exits.
    pub fn send(&self, mut frame: ConnFrame) {
        if !self.chat_parents.load(Ordering::Relaxed) {
            if let ConnFrame::Message(message) = &mut frame {
                message.parent_chat_id.clear();
                message.parent_chat_kind.clear();
            }
        }
        let _ = self.tx.send(WriterMsg::Frame(Box::new(frame)));
    }

    /// Surface non-fatal trouble to the operator (transient network, dropped
    /// oversize, …) without ending the session.
    pub fn warn(&self, message: impl Into<String>) {
        self.send(ConnFrame::Warn(WarnFromConn {
            message: message.into(),
        }));
    }

    /// End the session: the service transport died in a way only a respawn
    /// can cure (e.g. the sync loop hit an invalid token). The serve loop
    /// exits non-zero promptly so the host's restart budget applies.
    pub fn fatal(&self, message: impl Into<String>) {
        let _ = self.events.send(Event::Fatal(message.into()));
    }

    /// Build a detached sink for exercising handler code in tests; frames
    /// land on `frames`, `fatal` signals land on the returned receiver.
    #[doc(hidden)]
    pub fn detached(frames: mpsc::Sender<ConnFrame>) -> (Self, mpsc::Receiver<String>) {
        let (writer_tx, writer_rx) = mpsc::channel::<WriterMsg>();
        let (event_tx, event_rx) = mpsc::channel::<Event>();
        let (fatal_tx, fatal_rx) = mpsc::channel::<String>();
        thread::spawn(move || {
            while let Ok(msg) = writer_rx.recv() {
                if let WriterMsg::Frame(frame) = msg {
                    if frames.send(*frame).is_err() {
                        return;
                    }
                }
            }
        });
        thread::spawn(move || {
            while let Ok(event) = event_rx.recv() {
                if let Event::Fatal(msg) = event {
                    let _ = fatal_tx.send(msg);
                }
            }
        });
        (
            FrameSink {
                tx: writer_tx,
                events: event_tx,
                chat_parents: Arc::new(AtomicBool::new(true)),
            },
            fatal_rx,
        )
    }
}

/// Serve the protocol over stdio. The production entry point.
pub fn serve(config: &ServeConfig, service: impl Service) -> io::Result<()> {
    serve_on(io::stdin(), io::stdout(), config, service)
}

/// Serve the protocol over arbitrary streams — the testable entry point.
pub fn serve_on<R, W, S>(
    input: R,
    output: W,
    config: &ServeConfig,
    mut service: S,
) -> io::Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
    S: Service,
{
    let (frame_tx, frame_rx) = mpsc::channel::<WriterMsg>();
    let (event_tx, event_rx) = mpsc::channel::<Event>();

    let writer = thread::spawn({
        let events = event_tx.clone();
        move || write_loop(output, frame_rx, events)
    });
    let sink = FrameSink {
        tx: frame_tx.clone(),
        events: event_tx.clone(),
        chat_parents: Arc::new(AtomicBool::new(false)),
    };
    // The reader thread is deliberately detached: it sits in a blocking read
    // we cannot interrupt after `shutdown`; process exit reaps it.
    thread::spawn(move || read_loop(input, event_tx));

    let outcome = serve_loop(&event_rx, &sink, config, &mut service);

    // End-of-session sequence, in order: drop the service FIRST (its runtime
    // shuts down, cancelling in-flight tasks, whose responders queue their
    // error results), THEN the Close sentinel — everything queued up to it
    // is flushed to the host before the writer exits. Close (not channel
    // closure) is what guarantees prompt exit: a leaked FrameSink clone
    // somewhere must not be able to hold the wire open.
    drop(sink);
    drop(service);
    let _ = frame_tx.send(WriterMsg::Close);
    drop(frame_tx);
    let _ = writer.join();
    outcome
}

/// Sends `Fatal` if the owning thread dies without reporting a terminal
/// event (i.e. panics) — the serve loop must never block forever on a wire
/// whose pump threads are gone. (The event channel alone can't signal this:
/// `FrameSink` clones hold event senders, so the channel never closes.)
struct DeathGuard {
    events: mpsc::Sender<Event>,
    what: &'static str,
    armed: bool,
}

impl DeathGuard {
    fn new(events: mpsc::Sender<Event>, what: &'static str) -> Self {
        DeathGuard {
            events,
            what,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DeathGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self
                .events
                .send(Event::Fatal(format!("{} died unexpectedly", self.what)));
        }
    }
}

fn read_loop<R: Read>(input: R, events: mpsc::Sender<Event>) {
    let mut guard = DeathGuard::new(events.clone(), "stdin reader thread");
    let mut frames = FrameReader::new(BufReader::new(input));
    loop {
        match frames.next_frame() {
            Ok(Some(line)) => {
                if events.send(Event::Frame(line)).is_err() {
                    break; // serve loop gone; nothing left to do
                }
            }
            Ok(None) => {
                let _ = events.send(Event::Eof);
                break;
            }
            Err(err) => {
                let _ = events.send(Event::ReadError(err));
                break;
            }
        }
    }
    guard.disarm();
}

fn write_loop<W: Write>(
    mut out: W,
    frames: mpsc::Receiver<WriterMsg>,
    events: mpsc::Sender<Event>,
) {
    let mut guard = DeathGuard::new(events.clone(), "stdout writer thread");
    while let Ok(msg) = frames.recv() {
        let frame = match msg {
            WriterMsg::Frame(frame) => *frame,
            WriterMsg::Close => break,
        };
        // The full wire trace lives at debug (RUST_LOG=debug): one line per
        // frame crossing to the host, type only — content stays private.
        tracing::debug!("→ host: {}", frame.type_name());
        let Some(line) = render(&frame) else { continue };
        if let Err(err) = out.write_all(&line).and_then(|_| out.flush()) {
            let _ = events.send(Event::Fatal(format!("stdout write failed: {err}")));
            break;
        }
    }
    guard.disarm();
}

/// Encode one frame as an LF line, applying the oversize guard: an emitted
/// over-cap frame would be *silently skipped* by the host, so we degrade
/// loudly instead — a `result` shrinks to an error result (the host must not
/// wait 30 s on it), anything else becomes a `warn`.
fn render(frame: &ConnFrame) -> Option<Vec<u8>> {
    let mut line = match serde_json::to_vec(frame) {
        Ok(line) => line,
        Err(err) => {
            eprintln!(
                "[connsdk] BUG: failed to encode a {} frame: {err}",
                frame.type_name()
            );
            return None;
        }
    };
    if line.len() > MAX_FRAME_BYTES {
        eprintln!(
            "[connsdk] outbound {} frame is over the frame cap ({} bytes > {MAX_FRAME_BYTES}); degrading",
            frame.type_name(),
            line.len()
        );
        let fallback = match frame {
            ConnFrame::Result(r) => ConnFrame::Result(ResultFromConn {
                id: r.id.clone(),
                error: "internal: result exceeded the 4 MiB frame cap".into(),
                ..Default::default()
            }),
            other => ConnFrame::Warn(WarnFromConn {
                message: format!(
                    "dropped an oversized outbound {} frame ({} bytes over the 4 MiB cap)",
                    other.type_name(),
                    line.len() - MAX_FRAME_BYTES
                ),
            }),
        };
        line = serde_json::to_vec(&fallback).ok()?;
    }
    line.push(b'\n');
    Some(line)
}

fn serve_loop(
    events: &mpsc::Receiver<Event>,
    sink: &FrameSink,
    config: &ServeConfig,
    service: &mut dyn Service,
) -> io::Result<()> {
    // hello must hit stdout within 3 s of spawn — before any service work.
    sink.send(ConnFrame::Hello(HelloFromConn {
        name: config.name.clone(),
        version: config.version.clone(),
        protocol_min: config.protocol_min,
        protocol_max: config.protocol_max,
        capabilities: config.capabilities.clone(),
        secrets: config.secrets_decl(),
    }));

    let Some(session) = wait_hello_ack(events, config)? else {
        return Ok(()); // host vanished before the ack — clean exit
    };
    sink.chat_parents.store(
        session.protocol >= 2
            && session.host_consumes("chat_parents")
            && config
                .capabilities
                .features
                .iter()
                .any(|f| f == "chat_parents"),
        Ordering::Relaxed,
    );
    eprintln!(
        "[connsdk] handshake complete: protocol {}, host {}, data_dir {}",
        session.protocol, session.host_version, session.data_dir
    );

    let mut connected: Option<ConnectedFromConn> = None;
    loop {
        let event = events
            .recv()
            .map_err(|_| io::Error::other("event channel closed unexpectedly"))?;
        let line = match event {
            Event::Frame(line) => line,
            Event::Eof => return Ok(()),
            Event::ReadError(err) => {
                return Err(io::Error::other(format!("stdin read failed: {err}")))
            }
            Event::Fatal(msg) => return Err(io::Error::other(msg)),
        };
        let frame = match HostFrame::parse(&line) {
            Ok(ParsedHostFrame::Frame(frame)) => frame,
            Ok(ParsedHostFrame::Unknown(env)) => {
                // Tolerated by contract. When it carries an id it might be a
                // future command — answer so the host never waits out 30 s
                // on us (an unmatched result id is silently discarded).
                eprintln!("[connsdk] ignoring unknown frame type {:?}", env.frame_type);
                if !env.id.is_empty() {
                    sink.send(error_result(
                        env.id,
                        format!("unsupported command {:?}", env.frame_type),
                    ));
                }
                continue;
            }
            Ok(ParsedHostFrame::Invalid(env, err)) => {
                eprintln!(
                    "[connsdk] malformed {} frame from host ({err})",
                    env.frame_type
                );
                if !env.id.is_empty() {
                    sink.send(error_result(
                        env.id,
                        format!("malformed {} command: {err}", env.frame_type),
                    ));
                }
                continue;
            }
            Err(err) => {
                eprintln!("[connsdk] ignoring malformed frame from host ({err})");
                continue;
            }
        };
        match frame {
            HostFrame::HelloAck(_) => {
                eprintln!("[connsdk] ignoring unexpected extra hello_ack");
            }
            HostFrame::Shutdown => return Ok(()),
            HostFrame::Connect => {
                if let Some(identity) = &connected {
                    // Idempotent re-answer from cache, like connsdk; inbound
                    // delivery is NOT restarted.
                    sink.send(ConnFrame::Connected(identity.clone()));
                } else {
                    match service.connect(&session, sink) {
                        Ok(identity) => {
                            sink.send(ConnFrame::Connected(identity.clone()));
                            connected = Some(identity);
                            service.on_connected(&session, sink);
                        }
                        Err(ConnectError::Permanent(error)) => {
                            // Stay disconnected; the host may retry connect.
                            sink.send(ConnFrame::ConnectError(ConnectErrorFromConn { error }));
                        }
                        Err(ConnectError::Fatal(error)) => {
                            return Err(io::Error::other(format!("connect failed: {error}")));
                        }
                    }
                }
            }
            HostFrame::Typing(typing) => service.typing(typing, &session, sink),
            command => {
                let id = command
                    .command_id()
                    .expect("all remaining host frames carry a command id")
                    .to_string();
                let responder = Responder {
                    inner: Some((id, sink.clone())),
                };
                service.command(command, &session, sink, responder);
            }
        }
    }
}

/// Strict handshake: the first frame must be `hello_ack` with a protocol we
/// declared (connsdk parity — anything else is a confused host and fatal).
/// `Ok(None)` = stdin closed before the ack, which is the host dying, not an
/// error of ours: exit cleanly.
fn wait_hello_ack(
    events: &mpsc::Receiver<Event>,
    config: &ServeConfig,
) -> io::Result<Option<Session>> {
    let event = events
        .recv()
        .map_err(|_| io::Error::other("event channel closed before hello_ack"))?;
    let line = match event {
        Event::Frame(line) => line,
        Event::Eof => {
            eprintln!("[connsdk] stdin closed before hello_ack — host gone; exiting");
            return Ok(None);
        }
        Event::ReadError(err) => {
            return Err(io::Error::other(format!(
                "stdin read failed before hello_ack: {err}"
            )))
        }
        Event::Fatal(msg) => return Err(io::Error::other(msg)),
    };
    let ack = match HostFrame::parse(&line) {
        Ok(ParsedHostFrame::Frame(HostFrame::HelloAck(ack))) => ack,
        Ok(ParsedHostFrame::Frame(other)) => {
            return Err(io::Error::other(format!(
                "expected hello_ack, got a {other:?} frame"
            )))
        }
        Ok(ParsedHostFrame::Unknown(env)) => {
            return Err(io::Error::other(format!(
                "expected hello_ack, got unknown frame type {:?}",
                env.frame_type
            )))
        }
        Ok(ParsedHostFrame::Invalid(env, err)) => {
            return Err(io::Error::other(format!(
                "malformed {} during handshake: {err}",
                env.frame_type
            )))
        }
        Err(err) => {
            return Err(io::Error::other(format!(
                "malformed handshake frame: {err}"
            )))
        }
    };
    if ack.protocol < config.protocol_min || ack.protocol > config.protocol_max {
        // Should be unreachable — the host refuses before acking a version
        // outside our declared range — but never continue on a protocol we
        // did not agree to speak.
        return Err(io::Error::other(format!(
            "host negotiated unsupported protocol {} (we speak {}..{})",
            ack.protocol, config.protocol_min, config.protocol_max
        )));
    }
    let host_version = if ack.terva_version.is_empty() {
        ack.zot_version
    } else {
        ack.terva_version
    };
    Ok(Some(Session {
        protocol: ack.protocol,
        host_version,
        data_dir: ack.data_dir,
        host_features: ack
            .capabilities
            .map(|caps| caps.features)
            .unwrap_or_default(),
    }))
}

fn error_result(id: String, error: String) -> ConnFrame {
    ConnFrame::Result(ResultFromConn {
        id,
        error,
        ..Default::default()
    })
}
