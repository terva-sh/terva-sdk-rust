//! terva extension author SDK — the `ext.Extension` analog in Rust.
//!
//! An extension registers what it contributes (tools, standing context),
//! then serves a synchronous run loop: the host drives `tool_call`s, the
//! SDK owns the wire (framing via terva-wire, typed frames via
//! terva-extproto), the handshake, the [`Host`] dirs (refreshed on
//! `session_start`), and the self-[`Jail`] discipline. The extension owns
//! its schema, descriptions, and handlers — nothing else.
//!
//! ```no_run
//! use terva_extsdk::{Authority, Extension, Tool, ToolResult};
//!
//! Extension::new("greet", "1.0.0")
//!     .context("Prefer `greet` when the user wants a greeting.")
//!     .tool(
//!         Tool::new("greet", "Greet someone", r#"{"type":"object"}"#)
//!             .authority(Authority::LocalRead)
//!             .read_only(),
//!         |call, _host| {
//!             let name = call.arg_str("name").unwrap_or("world");
//!             ToolResult::text(format!("hello, {name}"))
//!         },
//!     )
//!     .run()
//!     .unwrap();
//! ```
//!
//! Grown by demand (the pattern set by terva-ext-index's extraction
//! sketch): tools, standing context, cwd-following, min-protocol
//! negotiation, the protocol-5 **connector carrier** (an extension that
//! is also a chat connector — see [`Extension::connector`] and the
//! [`carrier`] module docs), and the protocol-6 **runtime secrets**
//! ([`Host::secret`] and friends — brokered by the host, so a credential
//! your extension acquires never lands in `ext-data/` in the clear) are
//! the current rows; commands, panels, and interceptors arrive with
//! their first consumer.
//!
//! Handlers run on a dedicated dispatch worker (FIFO — calls stay
//! serialized in arrival order), not on the run loop: the secret verbs
//! BLOCK on a host reply, and that reply arrives through the loop the
//! handler must therefore not be standing on. The loop remains the
//! single writer; the worker only ever sends it events.
//!
//! # Features
//!
//! `carrier` (**off by default**) enables the protocol-5 connector role:
//! [`Extension::connector`], [`ConnectorRole`], and the `chat` tunnel
//! handling. It links the whole connector SDK, and connsdk's at-rest
//! sealing links `age` behind it — 129 packages in the dependency graph
//! against 14 without. A tools-only extension should never pay that, so
//! it opts in rather than out:
//!
//! ```toml
//! terva-extsdk = { git = "…", tag = "…", features = ["carrier"] }
//! ```
//!
//! With the feature off, a `chat_open` (which a host has no reason to
//! send — it follows a `register_connector` this extension never emits)
//! is still answered with a `chat_down`, so nothing waits on a reply
//! that is not coming.
//!
//! # Protocol compatibility
//!
//! Runs against **extension protocol ≥ 1**; declare your real floor with
//! [`Extension::min_protocol`] (cwd-following via `session_start` needs
//! ≥ 2). The connector carrier activates only on hosts speaking ≥ 5 — on
//! an older host the role lies dormant (no `chat_open` ever comes; the
//! run loop logs this at handshake). The tunnel's inner protocol is
//! whatever terva-connsdk range the [`ConnectorRole`] declares. The
//! secret verbs need a host speaking **≥ 6**: against an older host they
//! fail fast with a protocol error — declare `min_protocol(6)` if your
//! extension cannot work without them.

#[cfg(feature = "carrier")]
mod carrier;
mod jail;

#[cfg(feature = "carrier")]
pub use carrier::ConnectorRole;
pub use jail::{Jail, JailError};

use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use serde_json::value::RawValue;
#[cfg(feature = "carrier")]
use terva_extproto::ChatFrame;
use terva_extproto::{
    ChatDownFromExt, ContentBlock, ExtFrame, HelloFromExt, HostFrame, ParsedHostFrame,
    RegisterContextFromExt, RegisterToolFromExt, SecretDeleteFromExt, SecretGetFromExt,
    SecretListFromExt, SecretSetFromExt, SubscribeFromExt, ToolCallFromHost, ToolResultFromExt,
    EVENT_SESSION_START, MAX_FRAME_BYTES,
};
use terva_wire::FrameReader;

/// What drives one turn of the run loop: a host frame from the reader
/// thread, an engine-side event from a live chat session, or a
/// dispatch-worker event. Everything funnels into one channel so the loop
/// stays the single writer.
pub(crate) enum LoopEvent {
    Frame(Vec<u8>),
    Eof,
    ReadError(io::Error),
    /// One inner connproto frame from the engine (LF stripped); the
    /// loop wraps it in a `chat` envelope.
    #[cfg(feature = "carrier")]
    ChatOut {
        id: String,
        line: Vec<u8>,
    },
    /// The engine for session `id` ended; empty error = orderly.
    #[cfg(feature = "carrier")]
    ChatEnded {
        id: String,
        error: String,
    },
    /// The dispatch worker finished a tool call; the loop writes its
    /// result (the worker never touches the wire).
    ToolDone {
        id: String,
        result: ToolResult,
    },
    /// A handler wants a blocking ext→host request on the wire (the
    /// protocol-6 secret verbs). The loop writes `frame` and routes the
    /// host's reply — matched by `id` — back through `reply`. Boxed:
    /// `ExtFrame`'s largest variants would otherwise dominate every
    /// event this channel carries.
    SecretRequest {
        id: String,
        frame: Box<ExtFrame>,
        reply: mpsc::SyncSender<HostFrame>,
    },
}

/// One unit of dispatch-worker work: a real call to run, or an answer
/// already decided (a malformed call's error) that rides the same FIFO
/// lane so results keep coming back in call order.
enum Job {
    Call(ToolCall, Host),
    Answer(String, ToolResult),
}

/// Why the loop is waiting out its in-flight calls before exiting.
enum Closing {
    /// Orderly `shutdown`: results first, then `shutdown_ack`, then exit.
    Shutdown,
    /// The host closed the wire: results still get written (a scripted
    /// host reads them after EOF), but nothing acks.
    Eof,
}

/// Go's `defaultRequestTimeout`: how long a blocking ext→host request
/// waits before reporting the host unresponsive.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The ext→host request side of the protocol-6 secret verbs — cloned into
/// each dispatch's [`Host`] snapshot. A request is WRITTEN by the run loop
/// (the single-writer invariant is structural: the worker only ever sends
/// an event) and the reply is routed back by id while the loop keeps
/// pumping frames — which is exactly why handlers run on the dispatch
/// worker rather than the loop thread: a handler blocking here must not
/// block the thread that must deliver its reply.
#[derive(Debug, Clone)]
struct SecretBroker {
    events: mpsc::Sender<LoopEvent>,
    seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl SecretBroker {
    fn request(&self, build: impl FnOnce(String) -> ExtFrame) -> io::Result<HostFrame> {
        let id = format!(
            "req-{}",
            self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
        );
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.events
            .send(LoopEvent::SecretRequest {
                id: id.clone(),
                frame: Box::new(build(id)),
                reply: reply_tx,
            })
            .map_err(|_| io::Error::other("the extension run loop is gone"))?;
        match reply_rx.recv_timeout(REQUEST_TIMEOUT) {
            Ok(frame) => Ok(frame),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(io::Error::other("timed out waiting for host reply"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("the wire closed before the host replied"))
            }
        }
    }
}

/// A tool's effect class (`core.Authority`) — the richer successor to the
/// bare read-only bit. An unknown value is treated as side-effecting by
/// the host, so lying here only cheats your own user's policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authority {
    LocalRead,
    WorkspaceMutation,
    ProcessExecution,
    NetworkRead,
    ExternalMutation,
}

impl Authority {
    pub fn as_str(self) -> &'static str {
        match self {
            Authority::LocalRead => "local-read",
            Authority::WorkspaceMutation => "workspace-mutation",
            Authority::ProcessExecution => "process-execution",
            Authority::NetworkRead => "network-read",
            Authority::ExternalMutation => "external-mutation",
        }
    }
}

/// One tool's registration: name, description, JSON Schema (a string,
/// validated at startup and passed through byte-exact), and the optional
/// policy declarations.
pub struct Tool {
    name: String,
    description: String,
    schema: String,
    read_only: bool,
    authority: Option<Authority>,
    essential: bool,
}

impl Tool {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        schema: impl Into<String>,
    ) -> Self {
        Tool {
            name: name.into(),
            description: description.into(),
            schema: schema.into(),
            read_only: false,
            authority: None,
            essential: false,
        }
    }

    /// Declare the tool side-effect free (the MCP readOnlyHint analog).
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Declare the tool's effect class.
    pub fn authority(mut self, authority: Authority) -> Self {
        self.authority = Some(authority);
        self
    }

    /// Keep this tool advertised every turn even under lazy tool
    /// visibility — for the tool your standing context tells the model to
    /// reach for first.
    pub fn essential(mut self) -> Self {
        self.essential = true;
        self
    }
}

/// One incoming tool invocation. `args` is pre-parsed; the typed helpers
/// cover the common shapes and [`ToolCall::args`] exposes the rest.
pub struct ToolCall {
    pub id: String,
    pub name: String,
    args: serde_json::Value,
}

impl ToolCall {
    fn from_frame(frame: ToolCallFromHost) -> Self {
        let args = frame
            .args
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw.get()).ok())
            .unwrap_or(serde_json::Value::Null);
        ToolCall {
            id: frame.id,
            name: frame.name,
            args,
        }
    }

    pub fn args(&self) -> &serde_json::Value {
        &self.args
    }

    pub fn arg_str(&self, key: &str) -> Option<&str> {
        self.args.get(key).and_then(|v| v.as_str())
    }

    pub fn arg_u64(&self, key: &str) -> Option<u64> {
        self.args.get(key).and_then(|v| v.as_u64())
    }

    pub fn arg_bool(&self, key: &str) -> Option<bool> {
        self.args.get(key).and_then(|v| v.as_bool())
    }
}

/// A tool invocation's outcome.
pub struct ToolResult {
    content: Vec<ContentBlock>,
    is_error: bool,
}

impl ToolResult {
    /// A successful text result.
    pub fn text(text: impl Into<String>) -> Self {
        ToolResult {
            content: vec![ContentBlock::text(text)],
            is_error: false,
        }
    }

    /// An error the model can read and act on.
    pub fn error(message: impl Into<String>) -> Self {
        ToolResult {
            content: vec![ContentBlock::text(message)],
            is_error: true,
        }
    }

    /// Arbitrary content blocks (images, mixed content).
    pub fn with_content(content: Vec<ContentBlock>) -> Self {
        ToolResult {
            content,
            is_error: false,
        }
    }
}

/// Host-provided identity and locations, captured from the handshake.
/// `cwd` refreshes on every `session_start` (e.g. after `/cd`);
/// `data_dir`/`extension_dir` are fixed for the process lifetime.
///
/// A handler receives a SNAPSHOT taken when its call was dispatched: a
/// `session_start` that lands mid-call updates the loop's copy, not the
/// one already in the handler's hands.
#[derive(Debug, Clone, Default)]
pub struct Host {
    cwd: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    extension_dir: Option<PathBuf>,
    protocol_version: i64,
    host_version: String,
    secrets: Option<SecretBroker>,
}

impl Host {
    /// The live workspace directory (the launch cwd until a
    /// `session_start` moves it).
    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    pub fn data_dir(&self) -> Option<&Path> {
        self.data_dir.as_deref()
    }

    pub fn extension_dir(&self) -> Option<&Path> {
        self.extension_dir.as_deref()
    }

    /// The host's negotiated protocol version (0 before the handshake).
    pub fn protocol_version(&self) -> i64 {
        self.protocol_version
    }

    pub fn host_version(&self) -> &str {
        &self.host_version
    }

    /// The jail roots a file-touching tool may read inside: the workspace
    /// plus the extension's own dirs. Falls back to the process cwd if
    /// the host never sent one, so a well-behaved host that omitted the
    /// field never yields an empty (refuse-everything) jail.
    pub fn jail(&self) -> Jail {
        let mut roots: Vec<PathBuf> = Vec::new();
        match &self.cwd {
            Some(cwd) => roots.push(cwd.clone()),
            None => {
                if let Ok(dir) = std::env::current_dir() {
                    roots.push(dir);
                }
            }
        }
        if let Some(dir) = &self.data_dir {
            roots.push(dir.clone());
        }
        if let Some(dir) = &self.extension_dir {
            roots.push(dir.clone());
        }
        Jail::new(roots)
    }

    /// Resolve a (possibly relative) tool argument inside the jail:
    /// relative paths join the live cwd, then the result is
    /// canonicalized and confined.
    pub fn resolve_in_jail(&self, path: &str) -> Result<PathBuf, JailError> {
        let candidate = Path::new(path);
        let resolved = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            match &self.cwd {
                Some(cwd) => cwd.join(candidate),
                None => candidate.to_path_buf(),
            }
        };
        self.jail().resolve(&resolved)
    }

    // --- Secrets the extension acquires at RUNTIME (protocol 6) ---
    //
    // An OAuth token you negotiated, a key a user pasted into your own UI:
    // before protocol 6 the only place for it was your `ext-data/`
    // directory, in the clear, where a model reading files finds it. The
    // host brokers these instead — they live in terva's own scoped store,
    // sealed with terva's key. Your extension gets no key of its own,
    // deliberately: it never runs when terva does not, and brokered
    // storage means a key rotation reaches your secrets even while your
    // extension is stopped.
    //
    // Scoping is HOST-enforced: the frames carry no scope and the driver
    // substitutes your manifest name. One extension cannot read another's.
    //
    // These BLOCK on a host reply (up to 30 s). Declare
    // [`Extension::min_protocol`]\(6\) if your extension needs them —
    // against an older host they fail fast with a protocol error rather
    // than hanging. NOT for config secrets: those already arrive opened.

    fn secret_broker(&self) -> io::Result<&SecretBroker> {
        let broker = self.secrets.as_ref().ok_or_else(|| {
            io::Error::other("secrets are only available inside a running extension")
        })?;
        if self.protocol_version < 6 {
            return Err(io::Error::other(format!(
                "host speaks extension protocol {} but the secret verbs need 6 — \
                 declare min_protocol(6) if your extension requires them",
                self.protocol_version
            )));
        }
        Ok(broker)
    }

    /// Store one secret under this extension's own scope. An empty value
    /// deletes, so a caller clearing a credential need not pick a verb.
    pub fn set_secret(&self, key: impl Into<String>, value: impl Into<String>) -> io::Result<()> {
        let (key, value) = (key.into(), value.into());
        let reply = self
            .secret_broker()?
            .request(move |id| ExtFrame::SecretSet(SecretSetFromExt { id, key, value }))?;
        ack_reply(reply)
    }

    /// Read back one secret this extension stored. `Ok(None)` means
    /// nothing is stored under `key` — distinct from a stored empty
    /// value, so "never configured" and "explicitly cleared" stay
    /// tellable apart.
    pub fn secret(&self, key: impl Into<String>) -> io::Result<Option<String>> {
        let key = key.into();
        let reply = self
            .secret_broker()?
            .request(move |id| ExtFrame::SecretGet(SecretGetFromExt { id, key }))?;
        match reply {
            HostFrame::SecretValue(v) if !v.error.is_empty() => Err(io::Error::other(v.error)),
            HostFrame::SecretValue(v) if v.found => Ok(Some(v.value)),
            HostFrame::SecretValue(_) => Ok(None),
            other => Err(unexpected_reply(other)),
        }
    }

    /// Forget one secret. Missing is not an error.
    pub fn delete_secret(&self, key: impl Into<String>) -> io::Result<()> {
        let key = key.into();
        let reply = self
            .secret_broker()?
            .request(move |id| ExtFrame::SecretDelete(SecretDeleteFromExt { id, key }))?;
        ack_reply(reply)
    }

    /// This extension's stored key NAMES — never values.
    pub fn secret_keys(&self) -> io::Result<Vec<String>> {
        let reply = self
            .secret_broker()?
            .request(|id| ExtFrame::SecretList(SecretListFromExt { id }))?;
        match reply {
            HostFrame::SecretKeys(k) if !k.error.is_empty() => Err(io::Error::other(k.error)),
            HostFrame::SecretKeys(k) => Ok(k.keys),
            other => Err(unexpected_reply(other)),
        }
    }
}

fn ack_reply(reply: HostFrame) -> io::Result<()> {
    match reply {
        HostFrame::SecretAck(a) if a.error.is_empty() => Ok(()),
        HostFrame::SecretAck(a) => Err(io::Error::other(a.error)),
        other => Err(unexpected_reply(other)),
    }
}

fn unexpected_reply(frame: HostFrame) -> io::Error {
    io::Error::other(format!(
        "host answered with an unexpected {} frame",
        frame.type_name()
    ))
}

/// Read a file, bounded: `Ok(None)` means it exceeds `max` bytes — the
/// caller degrades ("too large; use `read`") instead of buffering it.
pub fn read_bounded(path: &Path, max: usize) -> io::Result<Option<Vec<u8>>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > max {
        Ok(None)
    } else {
        Ok(Some(buf))
    }
}

type Handler = Box<dyn FnMut(&ToolCall, &Host) -> ToolResult + Send>;

/// The extension: registration declarations plus the run loop.
pub struct Extension {
    name: String,
    version: String,
    min_protocol: i64,
    context: Option<String>,
    follow_cwd: bool,
    tools: Vec<(Tool, Handler)>,
    #[cfg(feature = "carrier")]
    connector: Option<carrier::ConnectorDecl>,
}

impl Extension {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Extension {
            name: name.into(),
            version: version.into(),
            min_protocol: 0,
            context: None,
            follow_cwd: false,
            tools: Vec::new(),
            #[cfg(feature = "carrier")]
            connector: None,
        }
    }

    /// The lowest host protocol this extension can run against
    /// (`RequireProtocol` analog). The host refuses to load when its
    /// version is lower; the run loop also verifies the ack itself.
    pub fn min_protocol(mut self, version: i64) -> Self {
        self.min_protocol = version;
        self
    }

    /// Standing system-prompt guidance (`register_context`).
    pub fn context(mut self, text: impl Into<String>) -> Self {
        self.context = Some(text.into());
        self
    }

    /// Subscribe to `session_start` and keep [`Host::cwd`] current across
    /// `/cd` and session switches — implies `min_protocol(2)` semantics
    /// but does not force the floor (an older host simply never moves it).
    pub fn follow_cwd(mut self) -> Self {
        self.follow_cwd = true;
        self
    }

    /// Register a tool with its handler. Handlers run on the dispatch
    /// worker — FIFO, so calls stay serialized in arrival order — and
    /// NOT on the run loop: a handler may block on a host reply (the
    /// protocol-6 secret verbs) without standing on the thread that
    /// must route that reply. A panicking handler answers an error
    /// result and the loop keeps serving.
    pub fn tool(
        mut self,
        tool: Tool,
        handler: impl FnMut(&ToolCall, &Host) -> ToolResult + Send + 'static,
    ) -> Self {
        self.tools.push((tool, Box::new(handler)));
        self
    }

    /// Declare this extension is ALSO a chat connector (extension
    /// protocol 5). The factory is invoked lazily, once per chat
    /// session, when a chat consumer selects this extension; the
    /// service it returns is the SAME `terva_connsdk::Service` a
    /// standalone connector implements, served by the standalone SDK's
    /// engine over the `chat` envelope tunnel. An `Err` from the
    /// factory fails the session with a reason-carrying `chat_down`.
    ///
    /// The extension's manifest must also declare `"connector": true` —
    /// the host refuses the role at the wire otherwise. On a host older
    /// than protocol 5 the role never activates (no `chat_open` will
    /// come); the run loop logs that at handshake time.
    ///
    /// Requires the **`carrier`** feature, which is off by default —
    /// it costs the whole connector SDK and, through its at-rest
    /// sealing, `age`.
    #[cfg(feature = "carrier")]
    pub fn connector<S, F>(mut self, role: ConnectorRole, mut factory: F) -> Self
    where
        S: terva_connsdk::Service + Send + 'static,
        F: FnMut() -> Result<S, String> + Send + 'static,
    {
        self.connector = Some(carrier::ConnectorDecl {
            role,
            factory: Box::new(move || {
                factory().map(|s| Box::new(s) as Box<dyn terva_connsdk::Service + Send>)
            }),
        });
        self
    }

    /// Serve the protocol over stdio. The production entry point.
    pub fn run(self) -> io::Result<()> {
        // Unlocked handles: stdin moves to the reader thread (a lock
        // guard is not Send); stdout stays on the run loop.
        self.run_on(io::stdin(), io::stdout().lock())
    }

    /// Serve the protocol over arbitrary streams — the testable entry
    /// point. The run loop owns the output (single-writer discipline);
    /// a reader thread pumps host frames into the event channel so the
    /// loop can also react to engine events from a live chat session.
    /// With no connector declared, behavior is the plain synchronous
    /// read-dispatch-answer loop.
    pub fn run_on<R, W>(mut self, input: R, mut output: W) -> io::Result<()>
    where
        R: Read + Send + 'static,
        W: Write,
    {
        // --- Registration phase: sent eagerly before hello_ack (the host
        // buffers registrations until `ready`), matching the Go SDK.
        let capabilities = if self.tools.is_empty() {
            Vec::new()
        } else {
            vec!["tools".to_string()]
        };
        emit(
            &self.name,
            &mut output,
            &ExtFrame::Hello(HelloFromExt {
                name: self.name.clone(),
                version: self.version.clone(),
                capabilities,
                min_protocol: self.min_protocol,
            }),
        )?;
        for (tool, _) in &self.tools {
            // Validated here so a bad schema fails startup loudly instead
            // of registering a broken tool. The newline check is a wire
            // constraint, not pedantry: the schema passes through as raw
            // bytes (RawValue), so a pretty-printed schema would embed
            // literal newlines inside an LF-delimited frame and corrupt
            // the stream.
            if tool.schema.contains(['\n', '\r']) {
                return Err(io::Error::other(format!(
                    "tool {:?} schema contains raw newlines; the wire is LF-delimited JSON — \
                     write the schema on a single line",
                    tool.name
                )));
            }
            let schema = RawValue::from_string(tool.schema.clone()).map_err(|err| {
                io::Error::other(format!(
                    "tool {:?} schema is not valid JSON: {err}",
                    tool.name
                ))
            })?;
            emit(
                &self.name,
                &mut output,
                &ExtFrame::RegisterTool(RegisterToolFromExt {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    schema,
                    read_only: tool.read_only,
                    authority: tool.authority.map(Authority::as_str).unwrap_or("").into(),
                    essential: tool.essential,
                    display: None,
                }),
            )?;
        }
        if let Some(text) = &self.context {
            emit(
                &self.name,
                &mut output,
                &ExtFrame::RegisterContext(RegisterContextFromExt { text: text.clone() }),
            )?;
        }
        #[cfg(feature = "carrier")]
        if self.connector.is_some() {
            // The role only; identity, protocol range, and capabilities
            // all travel in the inner connproto hello at chat_open time.
            emit(&self.name, &mut output, &ExtFrame::RegisterConnector)?;
        }
        if self.follow_cwd {
            emit(
                &self.name,
                &mut output,
                &ExtFrame::Subscribe(SubscribeFromExt {
                    events: vec![EVENT_SESSION_START.to_string()],
                    intercept: Vec::new(),
                }),
            )?;
        }
        emit(&self.name, &mut output, &ExtFrame::Ready)?;

        // --- Run loop: one event channel, fed by the stdin reader
        // thread, the dispatch worker, and, when a chat session is live,
        // its engine.
        let (events_tx, events) = mpsc::channel::<LoopEvent>();
        {
            // Deliberately detached: it sits in a blocking read we
            // cannot interrupt after shutdown; process exit reaps it.
            let events_tx = events_tx.clone();
            thread::spawn(move || {
                let mut frames = FrameReader::new(BufReader::new(input));
                loop {
                    match frames.next_frame() {
                        Ok(Some(line)) => {
                            if events_tx.send(LoopEvent::Frame(line)).is_err() {
                                return; // run loop gone; nothing left to do
                            }
                        }
                        Ok(None) => {
                            let _ = events_tx.send(LoopEvent::Eof);
                            return;
                        }
                        Err(err) => {
                            let _ = events_tx.send(LoopEvent::ReadError(err));
                            return;
                        }
                    }
                }
            });
        }

        // --- Dispatch worker: tool handlers run here, off the loop
        // thread, so a handler that BLOCKS on a host reply (the secret
        // verbs) never deadlocks the loop that must route that reply.
        // One worker, FIFO: calls stay serialized in arrival order, the
        // same ordering the old on-loop dispatch gave — and immediate
        // answers (a malformed call's error) ride the same lane, so
        // results still come back in call order. Panic isolation rides
        // along (catch_unwind per call).
        let (work_tx, work_rx) = mpsc::channel::<Job>();
        {
            let events_tx = events_tx.clone();
            let mut tools = std::mem::take(&mut self.tools);
            thread::spawn(move || {
                while let Ok(job) = work_rx.recv() {
                    let (id, result) = match job {
                        Job::Call(call, host) => {
                            let result = run_tool(&mut tools, &call, &host);
                            (call.id, result)
                        }
                        Job::Answer(id, result) => (id, result),
                    };
                    if events_tx.send(LoopEvent::ToolDone { id, result }).is_err() {
                        return; // run loop gone
                    }
                }
            });
        }

        let mut host = Host {
            secrets: Some(SecretBroker {
                events: events_tx.clone(),
                seq: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            }),
            ..Host::default()
        };
        #[cfg(feature = "carrier")]
        let mut chat: Option<carrier::ChatEngine> = None;
        // Blocking ext→host requests awaiting their reply, by request id.
        let mut pending: HashMap<String, mpsc::SyncSender<HostFrame>> = HashMap::new();
        // Tool calls handed to the worker whose results have not been
        // written yet — shutdown AND host EOF drain them, so every
        // tool_call the host sent still gets its result (before
        // shutdown_ack in the orderly case).
        let mut in_flight: usize = 0;
        let mut closing: Option<Closing> = None;
        loop {
            let event = events
                .recv()
                .map_err(|_| io::Error::other("event channel closed unexpectedly"))?;
            let line = match event {
                LoopEvent::Frame(line) => line,
                LoopEvent::Eof => {
                    // EOF: the host closed the wire. Stop any live
                    // engine (its threads are reaped by process exit,
                    // matching the Go SDK's non-joining teardown).
                    #[cfg(feature = "carrier")]
                    if let Some(mut engine) = chat.take() {
                        engine.stop();
                    }
                    // No reply is ever coming: dropping the repliers
                    // fails a blocked handler's request immediately
                    // instead of letting it wait out its 30 s.
                    pending.clear();
                    if in_flight > 0 {
                        closing = Some(Closing::Eof);
                        continue;
                    }
                    return Ok(());
                }
                LoopEvent::ReadError(err) => return Err(err),
                #[cfg(feature = "carrier")]
                LoopEvent::ChatOut { id, line } => {
                    // Wrap one inner connproto frame in a `chat`
                    // envelope. A displaced session's stragglers are
                    // forwarded too — the host drops stale ids.
                    let inner = String::from_utf8(line)
                        .ok()
                        .and_then(|s| RawValue::from_string(s).ok());
                    match inner {
                        Some(frame) => {
                            emit(
                                &self.name,
                                &mut output,
                                &ExtFrame::Chat(ChatFrame { id, frame }),
                            )?;
                        }
                        None => eprintln!(
                            "[{}] BUG: connector engine produced a non-JSON frame; dropped",
                            self.name
                        ),
                    }
                    continue;
                }
                #[cfg(feature = "carrier")]
                LoopEvent::ChatEnded { id, error } => {
                    // Ordered after the engine's last ChatOut: serve_on
                    // joins its writer before returning, and the exit
                    // path reports only then.
                    if chat.as_ref().is_some_and(|engine| engine.id == id) {
                        chat = None;
                    }
                    emit(
                        &self.name,
                        &mut output,
                        &ExtFrame::ChatDown(ChatDownFromExt { id, error }),
                    )?;
                    continue;
                }
                LoopEvent::ToolDone { id, result } => {
                    answer(&self.name, &mut output, id, result)?;
                    in_flight -= 1;
                    if in_flight == 0 {
                        // The drain completes: every dispatched call has
                        // answered.
                        match closing {
                            Some(Closing::Shutdown) => {
                                #[cfg(feature = "carrier")]
                                if let Some(mut engine) = chat.take() {
                                    engine.stop();
                                }
                                emit(&self.name, &mut output, &ExtFrame::ShutdownAck)?;
                                return Ok(());
                            }
                            Some(Closing::Eof) => return Ok(()),
                            None => {}
                        }
                    }
                    continue;
                }
                LoopEvent::SecretRequest { id, frame, reply } => {
                    // The loop is the single writer; the worker's request
                    // goes on the wire here, and the reply routes back by
                    // id. A failed write is fatal (dead wire) — pending
                    // repliers are dropped, unblocking their waiters.
                    pending.insert(id, reply);
                    emit(&self.name, &mut output, &frame)?;
                    continue;
                }
            };
            let parsed = match HostFrame::parse(&line) {
                Ok(parsed) => parsed,
                Err(err) => {
                    eprintln!("[{}] skipping unparseable frame: {err}", self.name);
                    continue;
                }
            };
            let frame = match parsed {
                ParsedHostFrame::Frame(frame) => frame,
                ParsedHostFrame::Unknown(env) => {
                    eprintln!("[{}] ignoring frame type {:?}", self.name, env.frame_type);
                    continue;
                }
                ParsedHostFrame::Invalid(env, err) => {
                    eprintln!(
                        "[{}] malformed {} frame from host ({err})",
                        self.name, env.frame_type
                    );
                    // A malformed tool_call still deserves an answer — the
                    // host is waiting on this id. Through the worker's
                    // FIFO lane, so its error keeps call order with the
                    // real dispatches around it.
                    if env.frame_type == "tool_call" && !env.id.is_empty() {
                        let error = ToolResult::error(format!("malformed tool_call: {err}"));
                        if work_tx.send(Job::Answer(env.id.clone(), error)).is_ok() {
                            in_flight += 1;
                        } else {
                            answer(
                                &self.name,
                                &mut output,
                                env.id,
                                ToolResult::error(format!("malformed tool_call: {err}")),
                            )?;
                        }
                    }
                    continue;
                }
            };
            match frame {
                HostFrame::HelloAck(ack) => {
                    if self.min_protocol > 0 && ack.protocol_version < self.min_protocol {
                        // The host should have refused the load; never run
                        // against a wire we declared we can't speak.
                        return Err(io::Error::other(format!(
                            "host speaks protocol {} but this extension requires {}",
                            ack.protocol_version, self.min_protocol
                        )));
                    }
                    host.protocol_version = ack.protocol_version;
                    host.host_version = ack.host_version().to_string();
                    host.cwd = path_of(&ack.cwd).or(host.cwd.take());
                    host.data_dir = path_of(&ack.data_dir);
                    host.extension_dir = path_of(&ack.extension_dir);
                    eprintln!(
                        "[{}] ready; protocol={} cwd={:?} data_dir={:?} extension_dir={:?}",
                        self.name,
                        host.protocol_version,
                        host.cwd,
                        host.data_dir,
                        host.extension_dir
                    );
                    #[cfg(feature = "carrier")]
                    if self.connector.is_some() && host.protocol_version < 5 {
                        // Feature detection per the protocol history:
                        // never sit waiting for a chat_open an older
                        // host will not send.
                        eprintln!(
                            "[{}] host speaks extension protocol {} (< 5): the connector role never activates",
                            self.name, host.protocol_version
                        );
                    }
                }
                HostFrame::Event(event) => {
                    // session_start re-fires on every switch and /cd; keep
                    // the live cwd current.
                    if event.event == EVENT_SESSION_START {
                        if let Some(cwd) = path_of(&event.cwd) {
                            host.cwd = Some(cwd);
                        }
                    }
                }
                HostFrame::ToolCall(call) => {
                    let call = ToolCall::from_frame(call);
                    let id = call.id.clone();
                    // Snapshot semantics: the handler sees the host state
                    // as of dispatch; a mid-call session_start updates
                    // only the loop's copy.
                    if work_tx.send(Job::Call(call, host.clone())).is_ok() {
                        in_flight += 1;
                    } else {
                        // Unreachable while the worker lives (panics are
                        // caught per call) — but the host is waiting on
                        // this id, so answer rather than starve it.
                        answer(
                            &self.name,
                            &mut output,
                            id,
                            ToolResult::error("the tool dispatcher is gone"),
                        )?;
                    }
                }
                HostFrame::SecretValue(reply) => {
                    route_reply(
                        &self.name,
                        &mut pending,
                        reply.id.clone(),
                        HostFrame::SecretValue(reply),
                    );
                }
                HostFrame::SecretAck(reply) => {
                    route_reply(
                        &self.name,
                        &mut pending,
                        reply.id.clone(),
                        HostFrame::SecretAck(reply),
                    );
                }
                HostFrame::SecretKeys(reply) => {
                    route_reply(
                        &self.name,
                        &mut pending,
                        reply.id.clone(),
                        HostFrame::SecretKeys(reply),
                    );
                }
                // Without the carrier there is no role to activate. The
                // host should never send this (chat_open only follows a
                // register_connector we did not send), but a chat
                // consumer left waiting for a chat_down that never comes
                // is a worse failure than an unnecessary answer.
                #[cfg(not(feature = "carrier"))]
                HostFrame::ChatOpen(open) => {
                    emit(
                        &self.name,
                        &mut output,
                        &ExtFrame::ChatDown(ChatDownFromExt {
                            id: open.id,
                            error: "extension does not provide a connector".to_string(),
                        }),
                    )?;
                }
                #[cfg(feature = "carrier")]
                HostFrame::ChatOpen(open) => {
                    // Last-open-wins: displace any stale session first.
                    // Its stragglers (including its eventual chat_down)
                    // keep the old id, which both sides drop.
                    if let Some(mut stale) = chat.take() {
                        stale.stop();
                    }
                    let down = match &mut self.connector {
                        None => Some("extension does not provide a connector".to_string()),
                        Some(decl) => {
                            match carrier::open(
                                &self.name,
                                &self.version,
                                decl,
                                open.id.clone(),
                                events_tx.clone(),
                            ) {
                                Ok(engine) => {
                                    chat = Some(engine);
                                    None
                                }
                                Err(error) => Some(error),
                            }
                        }
                    };
                    if let Some(error) = down {
                        emit(
                            &self.name,
                            &mut output,
                            &ExtFrame::ChatDown(ChatDownFromExt { id: open.id, error }),
                        )?;
                    }
                }
                #[cfg(feature = "carrier")]
                HostFrame::Chat(chat_frame) => match &mut chat {
                    Some(engine) if engine.id == chat_frame.id => {
                        if !engine.feed(chat_frame.frame.get()) {
                            // The engine stopped consuming long enough
                            // to blow the bounded backlog; its session
                            // is already broken (frames would go
                            // missing), so end it loudly rather than
                            // block the run loop.
                            eprintln!(
                                "[{}] chat engine backlog full; ending the session",
                                self.name
                            );
                            engine.stop();
                        }
                    }
                    _ => eprintln!(
                        "[{}] dropping chat frame for stale session {:?}",
                        self.name, chat_frame.id
                    ),
                },
                #[cfg(feature = "carrier")]
                HostFrame::ChatClose(close) => {
                    // The chat consumer left. The engine unwinds via
                    // EOF and its exit path sends the confirming
                    // chat_down; the process stays alive and a later
                    // chat_open starts a fresh session.
                    if let Some(engine) = &mut chat {
                        if engine.id == close.id {
                            engine.stop();
                        }
                    }
                }
                HostFrame::Shutdown => {
                    if in_flight > 0 {
                        // Drain: every tool_call the host sent still gets
                        // its result before shutdown_ack (the last
                        // ToolDone performs the ack and exit).
                        closing = Some(Closing::Shutdown);
                        continue;
                    }
                    #[cfg(feature = "carrier")]
                    if let Some(mut engine) = chat.take() {
                        engine.stop();
                    }
                    emit(&self.name, &mut output, &ExtFrame::ShutdownAck)?;
                    return Ok(());
                }
                other => {
                    eprintln!(
                        "[{}] ignoring unhandled {} frame",
                        self.name,
                        other.type_name()
                    );
                }
            }
        }
    }
}

/// Run one tool call (on the dispatch worker). One bad invocation must not
/// take the extension out for the rest of the session: a panicking handler
/// answers an error result (the default panic hook has already put the
/// details on stderr, which the host captures to the extension log).
fn run_tool(tools: &mut [(Tool, Handler)], call: &ToolCall, host: &Host) -> ToolResult {
    let Some((_, handler)) = tools.iter_mut().find(|(t, _)| t.name == call.name) else {
        return ToolResult::error(format!("unknown tool {:?}", call.name));
    };
    let run = std::panic::AssertUnwindSafe(move || handler(call, host));
    std::panic::catch_unwind(run).unwrap_or_else(|_| {
        ToolResult::error(format!(
            "internal error in tool {:?} (see the extension log); the tool is still running",
            call.name
        ))
    })
}

/// Deliver a host reply to the request waiting on its id. A reply nothing
/// waits for is stale (the waiter timed out) — logged, never fatal.
fn route_reply(
    name: &str,
    pending: &mut HashMap<String, mpsc::SyncSender<HostFrame>>,
    id: String,
    frame: HostFrame,
) {
    match pending.remove(&id) {
        // A dropped receiver means the waiter gave up; both are fine.
        Some(reply) => {
            let _ = reply.send(frame);
        }
        None => eprintln!(
            "[{name}] dropping {} reply for unknown request {id:?}",
            frame.type_name()
        ),
    }
}

fn path_of(field: &str) -> Option<PathBuf> {
    if field.is_empty() {
        None
    } else {
        Some(PathBuf::from(field))
    }
}

fn answer(name: &str, output: &mut impl Write, id: String, result: ToolResult) -> io::Result<()> {
    emit(
        name,
        output,
        &ExtFrame::ToolResult(ToolResultFromExt {
            id,
            content: result.content,
            is_error: result.is_error,
        }),
    )
}

/// Encode one frame as an LF line, applying the oversize guard: an
/// emitted over-cap frame would be silently skipped by the host, so a
/// tool result degrades to an error result (the host is waiting on its
/// id) and anything else is dropped with a log line.
fn emit(name: &str, output: &mut impl Write, frame: &ExtFrame) -> io::Result<()> {
    let mut line = serde_json::to_vec(frame).map_err(io::Error::other)?;
    if line.len() > MAX_FRAME_BYTES {
        eprintln!(
            "[{name}] outbound {} frame is over the frame cap ({} bytes); degrading",
            frame.type_name(),
            line.len()
        );
        match frame {
            ExtFrame::ToolResult(result) => {
                let fallback = ExtFrame::ToolResult(ToolResultFromExt {
                    id: result.id.clone(),
                    content: vec![ContentBlock::text(
                        "internal: tool result exceeded the 4 MiB frame cap",
                    )],
                    is_error: true,
                });
                line = serde_json::to_vec(&fallback).map_err(io::Error::other)?;
            }
            _ => return Ok(()), // dropped, with the log line above
        }
    }
    line.push(b'\n');
    output.write_all(&line)?;
    output.flush()
}
