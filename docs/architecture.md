# terva-sdk-rust — architecture

**Audience**: an engineer who builds on this SDK, extends it, or fixes
it.

**Scope**: how each crate is built, which invariants hold it together,
and where you add code. For the high-level model, read
[design.md](design.md) first.

**Version**: SDK 0.3.1. All crates move in lockstep.

Code in this document is abridged. `…` marks a cut. The source is the
authority.

---

## 1. Terminology

This document uses the terms in [design.md §1](design.md#1-terminology),
plus these.

| Term | Meaning |
|---|---|
| serve loop | The `terva-connsdk` protocol loop. It runs in `serve_loop`. |
| run loop | The `terva-extsdk` protocol loop. It runs in `Extension::run_on`. |
| event channel | The `mpsc` channel that feeds a loop. Every input arrives through it. |
| sink | A cloneable handle that queues a frame for the writer. |
| responder | The value that owes exactly one `result` for one command. |
| envelope | The `{type, id}` pair, recovered even when the body fails to decode. |
| engine | A `terva_connsdk::serve_on` instance inside a carrier. |
| dispatch worker | The extsdk thread that runs tool handlers. |
| broker | The extsdk request path for the protocol-6 secret verbs. |

---

## 2. Repository map

```
crates/
  terva-wire/      src/lib.rs                  framing
  terva-env/       src/lib.rs                  home dirs, private writes
  terva-connproto/ src/lib.rs                  connector frame types
                   tests/golden.rs             published-corpus conformance
                   tests/testdata/golden.jsonl vendored from terva
  terva-connsdk/   src/lib.rs                  the serve loop
                   src/sealed.rs               SealedState
                   tests/replay.rs             byte-exact host replay
                   tests/sealed_interop.rs     Go-sealed fixture
  terva-extproto/  src/lib.rs                  extension frame types
                   tests/golden.rs             published corpus
  terva-extsdk/    src/lib.rs                  the run loop
                   src/carrier.rs              protocol-5 connector role
                   src/jail.rs                 path confinement
                   tests/run.rs                scripted replay
                   tests/carrier.rs            duplex carrier harness
                   tests/secrets.rs            duplex secret harness
templates/
  connector/       a standalone connector, workspace-excluded
  bridge/          an extension + carrier, workspace-excluded
```

The templates are excluded from the workspace so that a copied
directory works standalone. CI still builds and lints them, so they
cannot rot.

### Build and gates

```bash
just test    # cargo test --workspace, plus the template builds
just ci      # fmt + clippy + locked tests + templates, both feature ways
```

`just ci` runs the workspace **twice**: with default features and with
`--all-features`. A feature that is only ever exercised in one position
breaks the first time somebody puts it in the other.

### The feature matrix

`terva-extsdk` has one feature, `carrier`, off by default:

```toml
[features]
default = []
carrier = ["dep:terva-connproto", "dep:terva-connsdk"]
```

It costs 129 packages in the dependency graph against 14 without,
because it links the whole connector SDK and, through `SealedState`,
`age`. Every `carrier` item in the source is gated:

```rust
#[cfg(feature = "carrier")]
mod carrier;
#[cfg(feature = "carrier")]
pub use carrier::ConnectorRole;
```

When you add code that touches the carrier, gate both the item and its
test file. `tests/carrier.rs` starts with `#![cfg(feature =
"carrier")]`.

---

## 3. Invariants

Do not break these. Each one has a failure the SDK exists to prevent.

1. **stdout is the wire.** Every diagnostic byte goes to stderr. One
   stray `println!` in a `run` path corrupts the frame stream.
2. **One writer.** Exactly one thread writes the wire. In connsdk it is
   the writer thread. In extsdk it is the run loop itself.
3. **Exactly one answer for each id.** A command with an id always gets
   one `result`. A `tool_call` always gets one `tool_result`. This
   includes malformed, unknown, panicking, and oversize cases.
4. **Bounded memory.** No inbound line is buffered above the cap plus
   one byte. No queue is unbounded where a peer controls the rate.
5. **Degrade loudly.** An oversize outbound frame becomes an error
   result or a warning. It is never dropped in silence.
6. **Declaration order is the wire order.** serde emits struct fields
   in declaration order. The structs mirror the Go structs
   field-for-field. Do not reorder fields.
7. **Never declare a version you do not mirror.** A protocol bump lands
   in the protocol crate before any SDK declares it.
8. **Secrets are 0600 in 0700 directories**, written by tmp-and-rename.

---

## 4. terva-wire — framing

The whole crate is a reader, a writer, and one constant.

```rust
pub const MAX_FRAME_BYTES: usize = 4 << 20;   // connproto.MaxFrameBytes
```

### The read algorithm

`FrameReader::next_frame` returns the payload of one line, or `None` at
EOF. The interesting part is the oversize path. A hostile peer can send
a multi-gigabyte line. The reader must not buffer it.

```rust
pub fn next_frame(&mut self) -> io::Result<Option<Vec<u8>>> {
    // One byte past the cap is all we ever retain of an oversized line.
    const KEEP: usize = MAX_FRAME_BYTES + 1;
    loop {
        let mut line: Vec<u8> = Vec::new();
        let mut total: usize = 0;      // bytes before the LF, incl. any CR
        let mut got_newline = false;
        loop {
            let available = self.inner.fill_buf()?;
            if available.is_empty() { break; }            // EOF
            match available.iter().position(|&b| b == b'\n') {
                Some(pos) => {
                    if line.len() < KEEP {
                        let take = pos.min(KEEP - line.len());
                        line.extend_from_slice(&available[..take]);
                    }
                    total += pos;                 // count everything
                    self.inner.consume(pos + 1);
                    got_newline = true;
                    break;
                }
                None => { …  /* same, for a chunk with no LF */ }
            }
        }
        if !got_newline && total == 0 { return Ok(None); }
        if total > MAX_FRAME_BYTES {
            eprintln!("[terva-wire] skipping oversized inbound frame …");
            if !got_newline { return Ok(None); }
            continue;                             // drain and recover
        }
        …
    }
}
```

Two counters do the work. `line` holds at most `KEEP` bytes. `total`
counts every byte before the LF. The size check uses `total`, so a
16 GiB line is measured but never stored.

### The Go parity rules

Each rule below matches `terva/packages/lineframe`. Each has a test in
the crate.

| Rule | Reason |
|---|---|
| A CR counts toward the limit. | Go trims the CR **after** the size check. A payload at exactly the cap plus CRLF is one byte over. |
| A line at exactly `MAX_FRAME_BYTES` is accepted. | Go rejects on `len > max`, not `>=`. |
| A final unterminated line is still delivered. | Go's reader does the same. |
| An oversize line is skipped, and the stream continues. | A single bad frame must not kill a session. |
| An empty line is skipped in silence. | A deliberate divergence: Go delivers it and lets the JSON layer reject it. Ours is more lenient. |

### The write side

```rust
pub fn write_frame(w: &mut impl Write, frame: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(frame).map_err(io::Error::other)?;
    if line.len() > MAX_FRAME_BYTES {
        return Err(io::Error::other(format!(
            "refusing to emit oversized frame ({} bytes > {} cap) — \
             the host would silently drop it", line.len(), MAX_FRAME_BYTES)));
    }
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}
```

Both SDKs have their own emit function instead of this one, because
each has a protocol-specific degradation. See §7.5 and §9.6. `terva-wire`
keeps this generic version for consumers that write their own loop.

---

## 5. terva-env — host conventions

Three responsibilities: find the home, write private files, and install
a panic hook.

### Home resolution

`terva_home()` mirrors `envcompat.Home()`, including the legacy
fallback:

```rust
pub fn terva_home() -> PathBuf {
    if let Some(home) = env_nonempty("TERVA_HOME") { return PathBuf::from(home); }
    if let Some(home) = env_nonempty("ZOT_HOME") {
        eprintln!("[terva-env] warning: ZOT_HOME is deprecated; set TERVA_HOME instead");
        return PathBuf::from(home);
    }
    let terva = os_default_dir("terva");
    if let Some(dir) = &terva {
        if dir.is_dir() { return dir.clone(); }
        if !dir.join(".zot-fallback-disabled").exists() {
            if let Some(zot) = os_default_dir("zot") {
                if zot.is_dir() { return zot; }
            }
        }
    }
    terva.unwrap_or_else(|| PathBuf::from(".terva"))
}
```

The OS default is `~/Library/Application Support/<name>` on macOS, and
`$XDG_STATE_HOME/<name>` or `~/.local/state/<name>` elsewhere.

### Private writes

```rust
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| …)?;
    fs::create_dir_all(dir)?;
    #[cfg(unix)] fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    #[cfg(unix)] fs::set_permissions(&tmp, Permissions::from_mode(0o600))?;
    fs::rename(&tmp, path)
}
```

The order matters. The temporary file gets its permission **before**
the rename, so the final path never exists with a wide mode.

### The panic hook

```rust
pub fn install_panic_hook(name: &'static str) {
    std::panic::set_hook(Box::new(move |info| {
        let mut err = io::stderr().lock();
        let _ = writeln!(err,
            "[{name}] panic (crashing; host restart budget applies): {info}\n{}",
            std::backtrace::Backtrace::force_capture());
    }));
}
```

The process still dies with a non-zero status, so the host's restart
budget applies. The hook only makes sure the panic reaches the log the
host captures.

---

## 6. The protocol crates

`terva-connproto` and `terva-extproto` have no logic and no I/O. They
are serde types and one parse function. Both follow the same five
rules.

### 6.1 Mirror the Go struct exactly

```rust
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelloFromConn {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    pub protocol_min: i64,
    pub protocol_max: i64,
    pub capabilities: Capabilities,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secrets: Option<SecretsDecl>,
}
```

- `#[serde(default)]` on the struct makes decode tolerant of an absent
  field.
- `skip_serializing_if` reproduces Go's `omitempty`, field by field.
  The helpers are `is_zero`, `is_false`, `String::is_empty`,
  `Vec::is_empty`, `Option::is_none`.
- Declaration order **is** the key order on the wire. Field order is
  part of the contract, not a style choice.

### 6.2 Decode Go's `null` collections as empty

Go marshals a nil slice as `null`, and Go's decoder treats `null` as a
no-op. serde would reject it and fail the whole frame.

```rust
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where D: serde::Deserializer<'de>, T: Default + Deserialize<'de> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
```

Every collection field carries `deserialize_with = "null_default"`.

### 6.3 Tag the outbound enum

```rust
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum ConnFrame {
    #[serde(rename = "hello")]     Hello(HelloFromConn),
    #[serde(rename = "connected")] Connected(ConnectedFromConn),
    …
}
```

Each enum also has `type_name()`, which returns the wire name for logs.
Keep the two in step when you add a variant.

### 6.4 Recover the envelope

Both crates return a three-way parse result, not a `Result<Frame>`.

```rust
pub enum ParsedHostFrame {
    /// A frame type we understand, fully decoded.
    Frame(HostFrame),
    /// Unknown frame type — tolerated by contract: log and skip.
    Unknown(FrameEnvelope),
    /// A known frame type whose body failed to decode.
    Invalid(FrameEnvelope, serde_json::Error),
}
```

`FrameEnvelope` is `{frame_type, id}`. This is what lets a loop answer
an error `result` for a command whose body did not decode. The Go
connsdk drops those, and the host burns its 30-second budget. This SDK
answers instead.

### 6.5 The two parse strategies

They differ, and the difference is deliberate.

**connproto** decodes from a `serde_json::Value` tree:

```rust
pub fn parse(line: &[u8]) -> Result<ParsedHostFrame, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(line)?;
    let envelope = FrameEnvelope { … };
    let decoded = match envelope.frame_type.as_str() {
        "hello_ack" => serde_json::from_value(value).map(HostFrame::HelloAck),
        …
        _ => return Ok(ParsedHostFrame::Unknown(envelope)),
    };
    …
}
```

**extproto** decodes from the **original bytes**:

```rust
pub fn parse(line: &[u8]) -> Result<ParsedHostFrame, serde_json::Error> {
    let probe: serde_json::Value = serde_json::from_slice(line)?;
    let envelope = FrameEnvelope { … };
    let decoded = match envelope.frame_type.as_str() {
        "tool_call" => serde_json::from_slice(line).map(HostFrame::ToolCall),
        "chat"      => serde_json::from_slice(line).map(HostFrame::Chat),
        …
    };
    …
}
```

extproto has raw passthrough fields: a tool call's `args`, a tool
schema, and the chat tunnel's inner frame. They are `Box<RawValue>`. A
round trip through a `Value` tree would re-encode them and change the
bytes. The probe finds the type; the real decode reads the line.

This is what makes the tunnel provably transparent:

```rust
pub struct ChatFrame {
    pub id: String,
    pub frame: Box<RawValue>,   // one connproto frame, verbatim
}
```

`terva-extproto` therefore enables the `raw_value` feature of
`serde_json`.

### 6.6 The command id

connproto also answers "which frames owe a result":

```rust
pub fn command_id(&self) -> Option<&str> {
    match self {
        HostFrame::Send(f) => Some(&f.id),
        …
        HostFrame::HelloAck(_) | HostFrame::Connect
        | HostFrame::Typing(_) | HostFrame::Shutdown => None,
    }
}
```

The serve loop relies on this being exhaustive. When you add a host
frame that carries an id, add it here too.

---

## 7. terva-connsdk — the serve loop

### 7.1 Threads and channels

```mermaid
graph TD
    stdin(["stdin"]) --> reader["reader thread<br/><i>read_loop</i>"]
    reader -->|"Event::Frame / Eof / ReadError"| events(("event channel"))
    sinkA["FrameSink clone<br/>in your Service"] -->|"Event::Fatal"| events
    events --> serveloop["serve loop<br/><i>serve_loop</i>"]
    serveloop -->|"WriterMsg::Frame"| wchan(("writer channel"))
    sinkA -->|"WriterMsg::Frame"| wchan
    wchan --> writer["writer thread<br/><i>write_loop</i>"]
    writer --> stdout(["stdout"])
    writer -.->|"Event::Fatal on write failure"| events

    classDef th fill:#fdf1e3,stroke:#d68b28
    class reader,serveloop,writer th
```

Three threads, two channels:

- The **reader thread** turns lines into events. The serve loop can
  therefore react to a dead transport instead of sitting blocked on
  stdin.
- The **serve loop** owns dispatch and the session state.
- The **writer thread** is the only code that touches stdout. Your
  service can hold `FrameSink` clones on any thread. Their bytes never
  interleave.

The reader thread is detached on purpose. After `shutdown` it sits in a
blocking read that we cannot interrupt. Process exit reaps it.

### 7.2 The event and message types

```rust
enum Event {
    Frame(Vec<u8>),
    Eof,                    // clean stdin EOF — a shutdown signal by contract
    ReadError(io::Error),
    Fatal(String),          // the wire or the service transport died
}

enum WriterMsg {
    Frame(Box<ConnFrame>),
    Close,                  // end-of-session sentinel from serve_on
}
```

`Close` is not the same as channel closure. A leaked `FrameSink` clone
— a stuck task, a reference cycle — would keep the channel open
forever. The sentinel guarantees a prompt exit.

### 7.3 The Responder contract

`Responder` makes "exactly one result" a property of the type system
plus one `Drop`.

```rust
pub struct Responder {
    // (command id, sink); taken on answer so Drop knows it was answered.
    inner: Option<(String, FrameSink)>,
}

impl Responder {
    pub fn ok(mut self, ok: CommandOk) {
        let (id, sink) = self.inner.take().expect("responder answered once");
        sink.send(ConnFrame::Result(ResultFromConn { id, message_id: ok.message_id,
                                                     chat_id: ok.chat_id,
                                                     error: String::new() }));
    }
    pub fn err(mut self, error: impl Into<String>) { … }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if let Some((id, sink)) = self.inner.take() {
            sink.send(error_result(id,
                "internal: command handler dropped without answering".into()));
        }
    }
}
```

`ok` and `err` take `self` by value, so a second answer does not
compile. A responder that is dropped unanswered — a handler bug, or a
cancelled async task — still answers. The host never waits out its
budget because of a bug on this side.

This is why a handler can move the responder into a task:

```rust
fn command(&mut self, command: HostFrame, _s: &Session,
           _sink: &FrameSink, responder: Responder) {
    let client = self.client.clone();
    self.runtime.spawn(async move {
        match client.send(…).await {
            Ok(id) => responder.ok(CommandOk { message_id: id, ..Default::default() }),
            Err(e) => responder.err(e.to_string()),
        }
    });
}
```

If the runtime shuts down and cancels that task, `Drop` answers.

### 7.4 The FrameSink

```rust
#[derive(Clone)]
pub struct FrameSink {
    tx: mpsc::Sender<WriterMsg>,
    events: mpsc::Sender<Event>,
}

impl FrameSink {
    pub fn send(&self, frame: ConnFrame) { let _ = self.tx.send(WriterMsg::Frame(Box::new(frame))); }
    pub fn warn(&self, message: impl Into<String>) { … }
    pub fn fatal(&self, message: impl Into<String>) {
        let _ = self.events.send(Event::Fatal(message.into()));
    }
}
```

`send` ignores a dead writer. That is not laziness: the serve loop
learns of the death through its own `Fatal` event, and one death must
not produce an error at every call site.

`fatal` is the path for a service transport that died in a way only a
respawn can cure. Example: the sync loop got an invalid token.

### 7.5 Outbound degradation

The writer thread renders each frame through `render`, which applies
the oversize guard:

```rust
fn render(frame: &ConnFrame) -> Option<Vec<u8>> {
    let mut line = match serde_json::to_vec(frame) { … };
    if line.len() > MAX_FRAME_BYTES {
        eprintln!("[connsdk] outbound {} frame is over the frame cap …", frame.type_name());
        let fallback = match frame {
            ConnFrame::Result(r) => ConnFrame::Result(ResultFromConn {
                id: r.id.clone(),
                error: "internal: result exceeded the 4 MiB frame cap".into(),
                ..Default::default()
            }),
            other => ConnFrame::Warn(WarnFromConn { message: format!(
                "dropped an oversized outbound {} frame …", other.type_name()) }),
        };
        line = serde_json::to_vec(&fallback).ok()?;
    }
    line.push(b'\n');
    Some(line)
}
```

A `result` shrinks to an error result, because the host is waiting on
that id. Anything else becomes a `warn`, because nothing waits on it.

### 7.6 The handshake

`wait_hello_ack` is strict. Anything that is not a valid `hello_ack`
ends the process:

```rust
let ack = match HostFrame::parse(&line) {
    Ok(ParsedHostFrame::Frame(HostFrame::HelloAck(ack))) => ack,
    Ok(ParsedHostFrame::Frame(other)) =>
        return Err(io::Error::other(format!("expected hello_ack, got a {other:?} frame"))),
    …
};
if ack.protocol < config.protocol_min || ack.protocol > config.protocol_max {
    // Should be unreachable — the host refuses before acking a version
    // outside our declared range — but never continue on a protocol we
    // did not agree to speak.
    return Err(io::Error::other(format!(
        "host negotiated unsupported protocol {} (we speak {}..{})",
        ack.protocol, config.protocol_min, config.protocol_max)));
}
```

One case is **not** an error: stdin closes before the ack. That is the
host dying, not a fault of ours, so `wait_hello_ack` returns `Ok(None)`
and the process exits 0.

The `Session` value is fixed here and never changes again:

```rust
pub struct Session {
    pub protocol: i64,
    pub host_version: String,   // terva_version, or the frozen zot_version
    pub data_dir: String,       // where inbound attachments must be staged
    pub host_features: Vec<String>,
}
```

`host_features` is what the host **consumes**. Check it before you emit
an optional construct:

```rust
if session.host_consumes("asks") { … }
```

### 7.7 Dispatch

The loop body is a match on the parsed frame. The three recovery paths
are the interesting part:

```rust
Ok(ParsedHostFrame::Unknown(env)) => {
    eprintln!("[connsdk] ignoring unknown frame type {:?}", env.frame_type);
    if !env.id.is_empty() {
        sink.send(error_result(env.id, format!("unsupported command {:?}", env.frame_type)));
    }
    continue;
}
Ok(ParsedHostFrame::Invalid(env, err)) => {
    eprintln!("[connsdk] malformed {} frame from host ({err})", env.frame_type);
    if !env.id.is_empty() {
        sink.send(error_result(env.id, format!("malformed {} command: {err}", env.frame_type)));
    }
    continue;
}
Err(err) => {  // not JSON at all: nothing to answer
    eprintln!("[connsdk] ignoring malformed frame from host ({err})");
    continue;
}
```

An unmatched result id is discarded by the host, so an unnecessary
answer is harmless. A missing answer is not.

`connect` is idempotent. A second `connect` re-answers from cache and
does **not** restart inbound delivery:

```rust
HostFrame::Connect => {
    if let Some(identity) = &connected {
        sink.send(ConnFrame::Connected(identity.clone()));
    } else {
        match service.connect(&session, sink) {
            Ok(identity) => {
                sink.send(ConnFrame::Connected(identity.clone()));
                connected = Some(identity);
                service.on_connected(&session, sink);
            }
            Err(ConnectError::Permanent(error)) =>
                sink.send(ConnFrame::ConnectError(ConnectErrorFromConn { error })),
            Err(ConnectError::Fatal(error)) =>
                return Err(io::Error::other(format!("connect failed: {error}"))),
        }
    }
}
```

`Permanent` means bad credentials or bad config. The host stops
retrying. `Fatal` means the network is down or the service is
unreachable. The process exits non-zero and the host's restart budget
applies. Do not confuse the two: a `Permanent` for a transient fault
disables the connector until a human intervenes.

`on_connected` exists so that inbound delivery starts **after**
`connected` is on the wire. If you deliver from `connect`, a message
can precede `connected`.

### 7.8 Teardown order

```rust
let outcome = serve_loop(&event_rx, &sink, config, &mut service);

// End-of-session sequence, in order: drop the service FIRST (its runtime
// shuts down, cancelling in-flight tasks, whose responders queue their
// error results), THEN the Close sentinel …
drop(sink);
drop(service);
let _ = frame_tx.send(WriterMsg::Close);
drop(frame_tx);
let _ = writer.join();
outcome
```

The order is load-bearing. The service dies first, so every cancelled
task's `Responder::drop` queues its error result. The `Close` sentinel
goes in after those. The writer flushes everything queued before it and
then exits. `join` makes the exit observable, which is what lets the
replay test assert bytes with no race.

### 7.9 The DeathGuard

The event channel never closes, because `FrameSink` clones hold event
senders. So a thread that panics could leave the serve loop blocked
forever. `DeathGuard` closes that gap:

```rust
struct DeathGuard { events: mpsc::Sender<Event>, what: &'static str, armed: bool }

impl Drop for DeathGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.events.send(Event::Fatal(format!("{} died unexpectedly", self.what)));
        }
    }
}
```

Both pump threads arm one at entry and disarm it on a normal return. If
you add a thread whose death the loop must notice, arm a guard in it.

---

## 8. SealedState — secrets at rest

`terva-connsdk/src/sealed.rs` is a Rust port of the host's
`connsdk/sealedstate.go` and the shared-file half of
`terva/packages/secrets`. It is byte-compatible on every artifact the
two sides exchange: the key file, the field encoding, and the bound
plaintext.

### 8.1 The layers of one sealed value

```mermaid
graph TD
    v["the plaintext value"]
    b["bound value, compact JSON<br/>b = the scope and the path<br/>v = the value"]
    a["age stream, binary<br/>two recipients: our key and terva's key"]
    e["base64"]
    f["field encoding<br/>enc:age:v2: + the base64"]
    j["the value at that JSON Pointer<br/>in config.json"]
    v --> b --> a --> e --> f --> j
```

The binding is the design point. A value that seals only itself can be
**moved** to another pointer whose consumer hands it somewhere visible.
The binding is the AAD trick done by hand:

```rust
fn encode_field(binding: &str, value: &str,
                recipients: &[&dyn age::Recipient]) -> io::Result<String> {
    if binding.is_empty() {
        return Err(io::Error::other("encode field: refusing to seal a value with no binding"));
    }
    let mut plain = Vec::new();
    let bound = serde_json::json!({"b": binding, "v": value});
    serde_json::to_writer(&mut plain, &bound).map_err(io::Error::other)?;
    let ct = encrypt(&plain, recipients)?;
    Ok(format!("{FIELD_PREFIX}{}", BASE64.encode(ct)))
}
```

`decode_field` is strict in both directions:

```rust
if got != binding {
    return Err(io::Error::other(format!(
        "encrypted value is bound to {got:?} but was found at {binding:?} — \
         it has been moved, and opening it here would hand it to the wrong consumer")));
}
```

There are two prefixes. `enc:age:v2:` is the bound encoding. The legacy
`enc:age:v1:` is unbound; the host's migration can still open one, but
a point of use refuses it. An unbound value cannot prove that it has
not been moved.

### 8.2 The document operations

Three functions work over the whole document. All three refuse an empty
declaration: no declaration means "unknown", never "clean".

| Function | Behavior |
|---|---|
| `seal_doc` | Encrypts each declared path that is still plaintext. Skips absent, empty, and already-sealed values. Rejects a non-string at a declared path. |
| `open_doc` | Decrypts each declared path. A value that is not sealed passes through, so a file written before sealing existed is still usable. |
| `clean_doc` | Reports whether each declared path is sealed, and names the first that is not. |

`seal_doc` is idempotent by design:

```rust
if s.is_empty() || is_encrypted_field(&s) { continue; }
```

Re-sealing on every write would churn the file. Worse, it would quietly
re-bind a value that had been moved there.

### 8.3 The public surface

```rust
let state = SealedState::new("matrix", ["/access_token"]);

let bytes: Vec<u8>  = state.load()?;         // declared secrets opened
state.save(&bytes)?;                          // declared secrets sealed

let cfg: Config = state.load_as()?;           // the typed pair
state.save_as(&cfg)?;

state.clean()?;                               // is the file on disk sealed?
let pubkey: Option<String> = state.recipient()?;
```

`SealedState::with_home` roots everything at an explicit home instead of
the process environment. One knob, not two: the state directory and the
recipient lookup must never disagree about which home they mean. Use it
in hermetic tests.

### 8.4 The five behaviors worth knowing

**A missing file is an empty document.** A connector that has never
been configured is a normal state, not an error:

```rust
let bytes = match fs::read(self.path()) {
    Ok(b) => b,
    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(b"{}".to_vec()),
    Err(e) => return Err(e),
};
```

Give your config type `#[serde(default)]`, or `load_as` fails on every
first run.

**Reads never mint a key.**

```rust
fn identity(&self, create: bool) -> io::Result<Option<Identity>> { … }
```

`load` passes `create: false`. Only a sealed `save` mints. A key minted
as a side effect of a read would register a component that holds no
secrets. `recipient()` also never mints, which is why
`ServeConfig::secrets_decl` stays silent until a key exists.

**No host recipient means plaintext.**

```rust
pub fn save(&self, doc: &[u8]) -> io::Result<()> {
    let Some(terva) = self.host_recipient()? else {
        return terva_env::write_private(&self.path(), &normalize(doc));
    };
    …
}
```

This is the only downgrade, and it is deliberate: a connector must stay
configurable on a host that never ran `terva secret init`. Any other
failure fails the write. Report the plaintext state to the operator —
`templates/connector` does it in both `setup` and `status`.

**The typed error hides the value.**

```rust
pub fn load_as<T: DeserializeOwned>(&self) -> io::Result<T> {
    let bytes = self.load()?;
    serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::other(format!(
            "parse {}: unexpected config shape at line {} column {}",
            self.path().display(), e.line(), e.column()))
    })
}
```

By this point the document holds **opened** secrets. serde's type
errors quote the value they choked on: `invalid type: string "syt_…"`.
A config schema change must not turn a connector's error log into the
leak the sealing exists to prevent. The error therefore reports a
position and never serde's message.

**`save_as` refuses a non-object up front.** `save` inherits an
asymmetry from the Go SDK: the plaintext path normalizes anything, the
sealing path insists on an object. Without the early check, an array
would write happily on a host without encryption and fail on one with
it — discovered on the day somebody turns encryption on.

### 8.5 The handshake declaration

`ServeConfig::secrets` and the state must be the **same value**, so
what is sealed and what is declared cannot drift:

```rust
fn secrets_decl(&self) -> Option<SecretsDecl> {
    let s = self.secrets.as_ref()?;
    if s.paths.is_empty() { return None; }
    match s.recipient() {
        Ok(Some(recipient)) if !recipient.is_empty() =>
            Some(SecretsDecl { recipient, paths: s.paths.clone() }),
        _ => None,
    }
}
```

A connector with no key has nothing to declare. To announce a recipient
it does not have would register a component that terva could never
re-seal to.

---

## 9. terva-extsdk — the run loop

### 9.1 Threads and channels

```mermaid
graph TD
    stdin(["stdin"]) --> reader["reader thread"]
    reader -->|"Frame / Eof / ReadError"| events(("event channel"))
    worker["dispatch worker<br/><i>tool handlers</i>"] -->|"ToolDone"| events
    worker -->|"SecretRequest"| events
    engine["connsdk engine<br/><i>carrier only</i>"] -->|"ChatOut / ChatEnded"| events
    events --> runloop["run loop<br/><i>the only writer</i>"]
    runloop -->|"Job::Call + Host snapshot"| worker
    runloop -->|"inner frames"| engine
    runloop --> stdout(["stdout"])

    classDef th fill:#fdf1e3,stroke:#d68b28
    class reader,worker,runloop,engine th
```

The shape differs from connsdk. Here the loop itself writes stdout, and
the extra thread is the dispatch worker.

```rust
pub(crate) enum LoopEvent {
    Frame(Vec<u8>),
    Eof,
    ReadError(io::Error),
    #[cfg(feature = "carrier")] ChatOut { id: String, line: Vec<u8> },
    #[cfg(feature = "carrier")] ChatEnded { id: String, error: String },
    ToolDone { id: String, result: ToolResult },
    SecretRequest { id: String, frame: Box<ExtFrame>, reply: mpsc::SyncSender<HostFrame> },
}
```

`SecretRequest` boxes its frame. `ExtFrame`'s largest variants would
otherwise set the size of every event this channel carries.

### 9.2 The registration phase

Registration is sent **eagerly**, before `hello_ack`. The host buffers
it until `ready`. This matches the Go SDK.

```rust
emit(&self.name, &mut output, &ExtFrame::Hello(HelloFromExt { … }))?;
for (tool, _) in &self.tools {
    if tool.schema.contains(['\n', '\r']) {
        return Err(io::Error::other(format!(
            "tool {:?} schema contains raw newlines; the wire is LF-delimited JSON — \
             write the schema on a single line", tool.name)));
    }
    let schema = RawValue::from_string(tool.schema.clone()).map_err(|err| { … })?;
    emit(&self.name, &mut output, &ExtFrame::RegisterTool(RegisterToolFromExt { … }))?;
}
if let Some(text) = &self.context { … }
#[cfg(feature = "carrier")]
if self.connector.is_some() { emit(…, &ExtFrame::RegisterConnector)?; }
if self.follow_cwd { … }                      // subscribe to session_start
emit(&self.name, &mut output, &ExtFrame::Ready)?;
```

The newline check is a wire constraint, not pedantry. The schema
travels as raw bytes, so a pretty-printed schema would embed literal
newlines inside an LF-delimited frame and corrupt the stream. Both
failures stop the process at start rather than register a broken tool.

`register_connector` carries the role only. Identity, protocol range,
and capabilities all travel in the inner connproto `hello` at
`chat_open` time.

### 9.3 The dispatch worker

```rust
enum Job {
    Call(ToolCall, Host),
    Answer(String, ToolResult),   // a decided answer, on the same FIFO lane
}

let (work_tx, work_rx) = mpsc::channel::<Job>();
thread::spawn(move || {
    while let Ok(job) = work_rx.recv() {
        let (id, result) = match job {
            Job::Call(call, host) => { let r = run_tool(&mut tools, &call, &host); (call.id, r) }
            Job::Answer(id, result) => (id, result),
        };
        if events_tx.send(LoopEvent::ToolDone { id, result }).is_err() { return; }
    }
});
```

Four properties come out of this one thread:

- **Handlers do not run on the loop.** A handler that blocks on a
  secret reply would otherwise be standing on the thread that must
  route that reply.
- **FIFO.** Results come back in call order.
- **Decided answers use the same lane.** A malformed `tool_call`'s
  error is a `Job::Answer`, so its error keeps call order with the real
  dispatches around it.
- **Panic isolation** lives in `run_tool`:

```rust
fn run_tool(tools: &mut [(Tool, Handler)], call: &ToolCall, host: &Host) -> ToolResult {
    let Some((_, handler)) = tools.iter_mut().find(|(t, _)| t.name == call.name) else {
        return ToolResult::error(format!("unknown tool {:?}", call.name));
    };
    let run = std::panic::AssertUnwindSafe(move || handler(call, host));
    std::panic::catch_unwind(run).unwrap_or_else(|_| {
        ToolResult::error(format!(
            "internal error in tool {:?} (see the extension log); the tool is still running",
            call.name))
    })
}
```

### 9.4 Host snapshots

```rust
HostFrame::ToolCall(call) => {
    let call = ToolCall::from_frame(call);
    let id = call.id.clone();
    // Snapshot semantics: the handler sees the host state as of dispatch;
    // a mid-call session_start updates only the loop's copy.
    if work_tx.send(Job::Call(call, host.clone())).is_ok() { in_flight += 1; }
    else { answer(&self.name, &mut output, id, ToolResult::error("the tool dispatcher is gone"))?; }
}
```

`Host` is `Clone`. A handler receives the state as of dispatch. A
`session_start` that lands mid-call moves the loop's copy, not the one
already in the handler's hands. This is what makes the jail stable for
the duration of one call.

### 9.5 The secret broker

The blocking verbs need a request on the wire and a reply routed back,
while the loop keeps pumping.

```mermaid
sequenceDiagram
    participant T as tool handler
    participant B as SecretBroker
    participant L as run loop
    participant H as host

    T->>B: host.secret("token")
    B->>L: LoopEvent::SecretRequest with id, frame, reply
    Note over B: The handler now blocks<br/>on reply_rx, up to 30 s.
    L->>L: pending.insert(id, reply)
    L->>H: secret_get with id and key
    Note over L: The loop keeps pumping.<br/>Other tool calls still dispatch.
    H->>L: secret_value with id, found, value
    L->>B: route_reply → reply.send(frame)
    B-->>T: Ok(Some(value))
```

```rust
impl SecretBroker {
    fn request(&self, build: impl FnOnce(String) -> ExtFrame) -> io::Result<HostFrame> {
        let id = format!("req-{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.events.send(LoopEvent::SecretRequest { id: id.clone(),
                                                    frame: Box::new(build(id)),
                                                    reply: reply_tx })
            .map_err(|_| io::Error::other("the extension run loop is gone"))?;
        match reply_rx.recv_timeout(REQUEST_TIMEOUT) {          // 30 s, Go parity
            Ok(frame) => Ok(frame),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::other("timed out waiting for host reply")),
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("the wire closed before the host replied")),
        }
    }
}
```

The version gate fails fast rather than hangs:

```rust
fn secret_broker(&self) -> io::Result<&SecretBroker> {
    let broker = self.secrets.as_ref().ok_or_else(|| { … })?;
    if self.protocol_version < 6 {
        return Err(io::Error::other(format!(
            "host speaks extension protocol {} but the secret verbs need 6 — \
             declare min_protocol(6) if your extension requires them", self.protocol_version)));
    }
    Ok(broker)
}
```

At EOF the loop clears `pending`. Dropping the repliers fails a blocked
handler at once, instead of making it wait out its 30 seconds for a
reply that is never coming.

A reply with no waiter is logged, never fatal. The waiter timed out.

### 9.6 Emit and degradation

```rust
fn emit(name: &str, output: &mut impl Write, frame: &ExtFrame) -> io::Result<()> {
    let mut line = serde_json::to_vec(frame).map_err(io::Error::other)?;
    if line.len() > MAX_FRAME_BYTES {
        eprintln!("[{name}] outbound {} frame is over the frame cap …", frame.type_name());
        match frame {
            ExtFrame::ToolResult(result) => {
                let fallback = ExtFrame::ToolResult(ToolResultFromExt {
                    id: result.id.clone(),
                    content: vec![ContentBlock::text(
                        "internal: tool result exceeded the 4 MiB frame cap")],
                    is_error: true });
                line = serde_json::to_vec(&fallback).map_err(io::Error::other)?;
            }
            _ => return Ok(()),               // dropped, with the log line above
        }
    }
    line.push(b'\n');
    output.write_all(&line)?;
    output.flush()
}
```

Same rule as connsdk's `render`: the frame somebody waits on degrades;
the rest is dropped with a log line.

### 9.7 Shutdown and EOF

```rust
enum Closing { Shutdown, Eof }
```

Both paths drain the in-flight calls first.

```rust
LoopEvent::ToolDone { id, result } => {
    answer(&self.name, &mut output, id, result)?;
    in_flight -= 1;
    if in_flight == 0 {
        match closing {
            Some(Closing::Shutdown) => {
                #[cfg(feature = "carrier")]
                if let Some(mut engine) = chat.take() { engine.stop(); }
                emit(&self.name, &mut output, &ExtFrame::ShutdownAck)?;
                return Ok(());
            }
            Some(Closing::Eof) => return Ok(()),
            None => {}
        }
    }
    continue;
}
```

The difference: `shutdown` ends with `shutdown_ack`; EOF does not,
because nothing is left to read it. Results are still written in the
EOF case, because a scripted host reads them after EOF.

### 9.8 The jail

```rust
pub fn resolve(&self, path: &Path) -> Result<PathBuf, JailError> {
    let canon = std::fs::canonicalize(path).map_err(JailError::NotFound)?;
    // Path::starts_with is component-wise, so "/a/bc" is NOT under "/a/b" —
    // no string-prefix false positives.
    if self.roots.iter().any(|root| canon.starts_with(root)) { Ok(canon) }
    else { Err(JailError::Outside) }
}
```

Three properties:

- Both the roots and the target are canonicalized, so a symbolic link
  inside the workspace that points out of it resolves outside every
  root and is refused.
- The check is component-wise, so no string-prefix false positive can
  pass.
- `resolve` returns the canonical path. Read **that** path, not the
  original. There is then no TOCTOU gap between the check and the read.

A root that cannot be canonicalized is dropped. An empty root set
refuses everything, which is the safe default. `Host::jail` falls back
to the process cwd when the host sent no cwd, so a well-behaved host
that omitted the field never yields a refuse-everything jail.

Use the helper rather than the jail directly. A handler returns a
`ToolResult`, not a `Result`, so turn each error into a result the model
can read:

```rust
|call, host| {
    let Ok(path) = host.resolve_in_jail(call.arg_str("path").unwrap_or("")) else {
        return ToolResult::error("path is outside the workspace, or does not exist");
    };
    match terva_extsdk::read_bounded(&path, 1 << 20) {
        Ok(Some(bytes)) => ToolResult::text(String::from_utf8_lossy(&bytes)),
        Ok(None) => ToolResult::error("file too large; use the host `read` tool"),
        Err(err) => ToolResult::error(format!("read failed: {err}")),
    }
}
```

---

## 10. The carrier

`terva-extsdk/src/carrier.rs` is a pump between two wires. The protocol
loop is `terva_connsdk::serve_on`, used verbatim.

### 10.1 The adapters

The engine wants a `Read` and a `Write`. The carrier supplies both.

```rust
/// The engine's stdin: LF-framed lines fed by the run loop. A closed
/// channel is EOF — the connsdk contract's clean-shutdown signal.
struct ChannelReader { rx: mpsc::Receiver<Vec<u8>>, buf: Vec<u8>, pos: usize }

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(line) => { self.buf = line; self.pos = 0; }
                Err(_) => return Ok(0),      // queued frames drain first
            }
        }
        let n = (self.buf.len() - self.pos).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The engine's stdout: each LF-framed inner frame becomes a ChatOut
/// event for the run loop to wrap in a `chat` envelope.
struct ChatWriter { id: String, events: mpsc::Sender<LoopEvent>, buf: Vec<u8> }

impl Write for ChatWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.is_empty() { continue; }
            if self.events.send(LoopEvent::ChatOut { id: self.id.clone(), line }).is_err() {
                return Err(io::Error::other("extension run loop gone"));
            }
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
```

The failed write is deliberate. It makes the engine's own writer thread
report fatal, and the engine unwinds through its normal teardown.

### 10.2 The session

```rust
pub(crate) fn open(name: &str, version: &str, decl: &mut ConnectorDecl,
                   id: String, events: mpsc::Sender<LoopEvent>) -> Result<ChatEngine, String> {
    let service = (decl.factory)()?;
    let config = ServeConfig {
        name: name.to_string(), version: version.to_string(),
        protocol_min: decl.role.protocol_min,
        protocol_max: decl.role.protocol_max,
        capabilities: decl.role.capabilities.clone(),
        // A carried connector is an extension: it lives in ext-data, is
        // spawned by the driver, and dies with it — the brokered secret
        // API is its storage story, not a key of its own.
        secrets: None,
    };
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(CHAT_ENGINE_BUFFER);   // 256
    thread::spawn(move || {
        let outcome = catch_unwind(AssertUnwindSafe(|| serve_on(reader, writer, &config, service)));
        let error = match outcome {
            Ok(Ok(())) => String::new(),
            Ok(Err(err)) => err.to_string(),
            Err(_) => "connector engine panicked (see the extension log)".to_string(),
        };
        let _ = events.send(LoopEvent::ChatEnded { id: engine_id, error });
    });
    Ok(ChatEngine { id, tx: Some(tx) })
}
```

Note `secrets: None`. A carried connector does not declare sealed state.
Only a standalone connector does.

### 10.3 The four ordering rules

**Bounded backlog.** Host-to-engine frames queue in a `sync_channel` of
256. A busy engine — blocked in a transport dial — must never block the
run loop, because tool calls arrive on the same stdin. A full backlog
ends the session loudly rather than losing frames:

```rust
pub fn feed(&mut self, inner: &str) -> bool {
    let Some(tx) = &self.tx else { return true };     // already stopping
    let mut line = inner.as_bytes().to_vec();
    line.push(b'\n');
    match tx.try_send(line) {
        Ok(()) => true,
        Err(mpsc::TrySendError::Full(_)) => false,     // caller ends the session
        Err(mpsc::TrySendError::Disconnected(_)) => { self.tx = None; true }
    }
}
```

**Stop by drop.** `stop()` sets `tx` to `None`. Nothing else. The
engine's reader drains the backlog, sees EOF, `serve_on` unwinds
through its normal teardown, and the exit path sends `ChatEnded`. The
method is idempotent.

**`chat_down` comes last.** `serve_on` joins its writer thread before
it returns, so every inner frame is already in the event channel when
the exit path reports the end. The run loop therefore emits
`chat_down` after the engine's final `chat`.

**Last open wins.** A new `chat_open` displaces a stale session. The
old session's stragglers keep the old id, and both sides drop stale
ids:

```rust
HostFrame::ChatOpen(open) => {
    if let Some(mut stale) = chat.take() { stale.stop(); }
    let down = match &mut self.connector {
        None => Some("extension does not provide a connector".to_string()),
        Some(decl) => match carrier::open(&self.name, &self.version, decl,
                                          open.id.clone(), events_tx.clone()) {
            Ok(engine) => { chat = Some(engine); None }
            Err(error) => Some(error),
        },
    };
    if let Some(error) = down {
        emit(&self.name, &mut output,
             &ExtFrame::ChatDown(ChatDownFromExt { id: open.id, error }))?;
    }
}
```

### 10.4 With the feature off

A `chat_open` still gets an answer:

```rust
#[cfg(not(feature = "carrier"))]
HostFrame::ChatOpen(open) => {
    emit(&self.name, &mut output, &ExtFrame::ChatDown(ChatDownFromExt {
        id: open.id,
        error: "extension does not provide a connector".to_string() }))?;
}
```

The host has no reason to send one: `chat_open` follows a
`register_connector` that this build never emits. But a chat consumer
that waits for a `chat_down` that never comes is a worse failure than
one unnecessary answer.

---

## 11. Recipes

### 11.1 Add a frame type to a protocol crate

1. Add the struct. Mirror the Go struct field-for-field, in declaration
   order. Add `#[serde(default)]`, the `skip_serializing_if` twins of
   Go's `omitempty`, and `null_default` for each collection.
2. Add the enum variant with its `#[serde(rename = "…")]`.
3. Add the arm in `type_name()`.
4. For a host frame, add the arm in `parse()`. In extproto, decode from
   `line`, never from the probe value.
5. For a connproto host frame that carries an id, add the arm in
   `command_id()`.
6. Add the golden case. connproto: the case is already in the vendored
   corpus, and `every_case_is_classified` fails until you handle it.
   extproto: add the case to the mirrored table by hand.

### 11.2 Add a host verb an extension can call

Follow the secret verbs. They are the worked example of a blocking
ext-to-host request.

1. Add the request frame to `ExtFrame` and the reply frame to
   `HostFrame` in `terva-extproto`.
2. Add a method on `Host` that goes through `SecretBroker::request`, or
   through a sibling broker if the semantics differ.
3. Add the reply arm in the run loop, and route it:

   ```rust
   HostFrame::SecretValue(reply) => {
       route_reply(&self.name, &mut pending, reply.id.clone(),
                   HostFrame::SecretValue(reply));
   }
   ```

4. Gate the version in your broker accessor, as `secret_broker` does.
   Fail fast. Never hang.
5. Add a duplex test in the style of `tests/secrets.rs`.

Do not run the request from the run loop. The loop must stay free to
route the reply.

### 11.3 Add a builder row to `Extension`

1. Add the field, and the chainable setter that returns `Self`.
2. Emit the registration frame in the registration phase, in the right
   order. The order is part of the contract.
3. If the row needs a host event, add a `subscribe` for it, as
   `follow_cwd` does.
4. If the row needs a protocol floor, check `ack.protocol_version` at
   handshake and report it on stderr, as the carrier does.

### 11.4 Add a crate for a new protocol (`terva-ctrlproto`)

Follow the pair pattern: one crate for types, one for the loop.

1. `terva-ctrlproto` depends on `terva-wire` and nothing else. Types
   only. No I/O.
2. `terva-ctrlsdk` holds the loop, the event channel, the single-writer
   discipline, and the exactly-one-answer rule.
3. Mirror the host source field-for-field, and build a golden suite
   before any consumer declares a version.
4. State the protocol range in the crate's `lib.rs` header, and add a
   row to the README table.

### 11.5 Move a connector between the two packagings

The `Service` impl does not change. Only `main` does.

Standalone:

```rust
terva_connsdk::serve(
    &ServeConfig {
        name: NAME.to_string(), version: VERSION.to_string(),
        protocol_min: 1, protocol_max: 2,
        capabilities: Capabilities { max_text_len: 4096, ..Default::default() },
        secrets: Some(sealed()),          // standalone connectors seal their own file
    },
    EchoService { … },
)
```

Carried by an extension:

```rust
Extension::new("bridge", VERSION)
    .min_protocol(2)
    .tool(…)
    .connector(
        ConnectorRole { protocol_min: 1, protocol_max: 2,
                        capabilities: Capabilities::default() },
        || Ok(EchoService),               // invoked once for each chat session
    )
    .run()
```

Add `features = ["carrier"]` to the `terva-extsdk` dependency, and
`"connector": true` to the extension manifest.

---

## 12. Test architecture

| Suite | Kind | What it proves |
|---|---|---|
| `terva-wire` unit tests | Parity | The CR rule, the exact-cap rule, oversize recovery, the final unterminated line. |
| `connproto/tests/golden.rs` | Corpus | Every case in terva's published `golden.jsonl` is exercised in exactly one direction. |
| `connsdk/tests/replay.rs` | Replay | The connector's side of a full conversation, byte for byte. |
| `connsdk/tests/sealed_interop.rs` | Fixture | A tree the real Go SDK sealed, opened by this port. |
| `extproto/tests/golden.rs` | Corpus | Every case in terva's published `golden.jsonl` (89, all 49 types) served in the direction it declares. |
| `extsdk/tests/run.rs` | Replay | Scripted host conversations through `run_on`. |
| `extsdk/tests/carrier.rs` | Duplex | A live connproto session through the tunnel, with a tool call served mid-session. |
| `extsdk/tests/secrets.rs` | Duplex | A handler blocks on a secret while the loop keeps pumping. |

### The corpus pattern

The corpus is driven case by case, never transcribed into Rust
literals. A transcription drifts in silence.

```rust
const CORPUS: &str = include_str!("testdata/golden.jsonl");
```

Each line is `{"name":…,"frame":…}` — extproto's adds `"dir"` — and
`frame` is a JSON **string**, so nobody re-encodes the bytes on the way
in. The completeness test is what keeps the suite honest as the corpus
grows: connproto requires each case to be classified in exactly one
direction, and extproto requires this crate to serve the direction the
fixture declares (`ext_to_host`, `host_to_ext`, or `both` for the chat
tunnel envelope). Either way a frame type added upstream fails the suite
instead of sitting unexercised.

The drift check against a real terva checkout is gated on an
environment variable. A released tree has no terva beside it, and a
path into one must never be baked into a published crate.

### The duplex harness

The scripted-input pattern cannot test the carrier or the secret verbs,
because both need the host to answer something the extension sent. The
duplex harness gives the test a live pair of channels and a bounded
wait for each expected frame:

```rust
struct ChanRead  { rx: mpsc::Receiver<Vec<u8>>, buf: Vec<u8>, pos: usize }
struct ChanWrite { tx: mpsc::Sender<Vec<u8>> }
```

Each expectation waits, with a timeout, for the next frame on the
extension's stdout. The tests are deterministic and contain no sleeps.
Copy this harness when you add a feature that needs a reply.

---

## 13. Failure modes

| Symptom | Cause | Where to look |
|---|---|---|
| The host reports a protocol error at start. | Something wrote to stdout that is not a frame. | Every `println!` in a `run` path. Diagnostics go to stderr. |
| The host waits 30 seconds, then reports a timeout. | A command got no result. | The `Responder` path. Check that a dropped responder is not being leaked into a detached task with no runtime. |
| A tool result never arrives. | The handler blocked forever. | Handlers run on one FIFO worker. One stuck handler stops every later call. |
| `chat_open` gets an immediate `chat_down`. | The factory returned `Err`, the `carrier` feature is off, or no connector is declared. | The factory, the Cargo feature, the manifest flag. |
| Chat frames stop, and the log says the backlog is full. | The engine stopped consuming for too long. | The `Service` blocks the serve loop. Move the work off it. |
| A sealed value refuses to open, and the error says it has been moved. | The ciphertext is at a different pointer than the one it was sealed for. | The declared paths. Do not move a sealed value between pointers; re-seal it. |
| The state file is plaintext. | The host has no recipient. | `<home>/config.json`. Run `terva secret init`, then save again. |
| A secret verb fails with a protocol error. | The host is below protocol 6. | Declare `min_protocol(6)` so the failure lands at load time. |
| A tool schema fails at start. | The schema is not valid JSON, or it contains a raw newline. | Write the schema on one line. |
| A path is refused by the jail. | It resolves outside the workspace and the extension directories. | This is correct. Extensions have no unjail. |

The full wire trace is at debug level in connsdk:

```rust
tracing::debug!("→ host: {}", frame.type_name());
```

It logs the frame **type** only. Content stays private. Run with
`RUST_LOG=debug`.

---

## 14. Release mechanics

- All crates version in lockstep. One `vX.Y.Z` tag moves every crate.
- Consumers pin the tag and commit `Cargo.lock`, so `--locked` builds
  are reproducible.
- Co-development uses a temporary `[patch]` on the git URL. Drop it,
  and the lock churn, before you commit.
- At 0.x, a patch bump is additive and a minor bump can break.
- [CHANGELOG.md](../CHANGELOG.md) is the release narrative. It states
  what each release means for code already written against the previous
  one. Update it in the same commit as the change.
- The public mirror carries a curated `release` branch. The cut process
  is maintainer-only and is not part of the public tree.

When you change a protocol range, update all three places: the crate's
`lib.rs` header, the README compatibility table, and the CHANGELOG.
