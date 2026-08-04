# terva-sdk-rust — design

**Audience**: a person who must decide whether to use this SDK, or who
wants a high-level model of how it works.

**Scope**: what the SDK does, how the parts fit together, and which
rules it holds for you. This document has almost no code. For the
implementation, read [architecture.md](architecture.md).

**Version**: this document describes SDK 0.3.1. All crates move in
lockstep.

---

## 1. Terminology

This document uses these terms with one meaning each.

| Term | Meaning |
|---|---|
| host | The terva process. It starts and controls the external processes. |
| external process | A connector or an extension. It runs beside the host and speaks to it over stdio. |
| connector | An external process that connects a chat service to terva. |
| extension | An external process that adds tools and context to terva. |
| carrier | One extension process that is also a connector. |
| wire | The stdio byte stream between the host and an external process. |
| frame | One JSON object on the wire. One line, one frame. |
| connproto | The connector protocol vocabulary. |
| extproto | The extension protocol vocabulary. |
| service | The code that talks to the chat service. You write it. |
| tool | A function the model can call. You write it. |
| SDK | The crates in this repository. |
| golden corpus | A set of exact frame bytes that terva publishes. Both proto crates vendor one and drive their suites from it. |

---

## 2. What this SDK is

terva starts connectors and extensions as separate processes. Each
process speaks a line-delimited JSON protocol over stdin and stdout.
The protocols are small, but they have exact rules. A hand-written
implementation must get all of them correct:

- the frame format and the 4 MiB size limit,
- the handshake and the version negotiation,
- one result for each command that carries an id,
- the failure behavior when a frame is too large, malformed, or
  unknown.

This SDK supplies those rules as Rust crates. You write the service or
the tools. The SDK owns the wire.

The SDK comes from two working programs: a Matrix connector and a
tree-sitter outline extension. Each API row exists because one of them
needed it.

```mermaid
graph LR
    subgraph host["terva host"]
        agent["agent / model"]
        chat["chat consumer"]
    end

    subgraph conn["connector process"]
        csdk["terva-connsdk"]
        svc["your Service"]
    end

    subgraph ext["extension process"]
        esdk["terva-extsdk"]
        tools["your tools"]
    end

    service["chat service<br/>Matrix, IRC, …"]

    chat <-->|"connproto over stdio"| csdk
    agent <-->|"extproto over stdio"| esdk
    csdk --- svc
    esdk --- tools
    svc <--> service
```

---

## 3. Do you need it?

Use this table to decide.

| Your goal | Use | Start from |
|---|---|---|
| Connect a chat service to terva | connector | `templates/connector` |
| Give the model new tools or context | extension | `templates/bridge` |
| Do both in one process, with shared state and credentials | carrier | `templates/bridge` with the `carrier` feature |
| Speak the control protocol | *not supported yet* | — |

```mermaid
flowchart TD
    start(["What do you build?"]) --> q1{"Does it deliver<br/>chat messages?"}
    q1 -->|no| ext["Extension<br/>terva-extsdk"]
    q1 -->|yes| q2{"Does it also give<br/>the model tools?"}
    q2 -->|no| conn["Standalone connector<br/>terva-connsdk"]
    q2 -->|yes| q3{"Must the tools and the<br/>chat side share state<br/>or credentials?"}
    q3 -->|no| both["Two processes:<br/>one connector, one extension"]
    q3 -->|yes| carrier["Carrier: one extension process<br/>terva-extsdk + carrier feature"]
```

The carrier is the reason the two protocol families live in one
repository. An extension that carries a connector implements the same
`Service` trait as a standalone connector. To move a connector between
the two packagings, you change a few lines of `main` and nothing else.

---

## 4. The parts

The SDK has six crates in two layers.

```mermaid
graph TD
    wire["terva-wire<br/><i>LF-JSON framing, 4 MiB cap</i>"]
    env["terva-env<br/><i>home dirs, private files</i>"]

    connproto["terva-connproto<br/><i>connector frame types</i>"]
    connsdk["terva-connsdk<br/><i>connector serve loop<br/>+ SealedState</i>"]

    extproto["terva-extproto<br/><i>extension frame types</i>"]
    extsdk["terva-extsdk<br/><i>extension run loop<br/>+ Jail + Host</i>"]

    wire --> connproto
    wire --> extproto
    connproto --> connsdk
    env --> connsdk
    extproto --> extsdk
    wire --> extsdk
    connsdk -.->|"carrier feature only"| extsdk
    connproto -.->|"carrier feature only"| extsdk

    classDef base fill:#e8f0fe,stroke:#5b7cfa
    classDef proto fill:#eef7ee,stroke:#4f9d5b
    classDef sdk fill:#fdf1e3,stroke:#d68b28
    class wire,env base
    class connproto,extproto proto
    class connsdk,extsdk sdk
```

| Crate | Role |
|---|---|
| `terva-wire` | Reads and writes frames. One JSON object for each line. 4 MiB limit. |
| `terva-env` | Finds the terva home. Writes secret files with 0600 permission in 0700 directories. |
| `terva-connproto` | The connector frame types. It has no logic and no I/O. |
| `terva-connsdk` | The connector serve loop, and `SealedState` for credentials at rest. |
| `terva-extproto` | The extension frame types. It has no logic and no I/O. |
| `terva-extsdk` | The extension run loop, the host directories, the path jail, and the optional carrier. |

Each protocol family has the same two-crate shape: one crate for the
types, one crate for the loop. You can use a protocol crate alone if
you want your own loop. Most authors do not.

---

## 5. How a connector works

A connector is a process. terva starts it with the verb `run` and then
speaks connproto over stdio.

```mermaid
sequenceDiagram
    participant H as terva host
    participant S as terva-connsdk
    participant Y as your Service

    Note over S: hello must reach stdout<br/>in 3 seconds
    S->>H: hello (name, version, protocol range,<br/>capabilities, secrets declaration)
    H->>S: hello_ack (protocol, data_dir, host features)
    Note over S: The session is fixed here.

    H->>S: connect
    S->>Y: connect()
    Y-->>S: identity, or a permanent error
    S->>H: connected
    S->>Y: on_connected()
    Note over Y: Start inbound delivery here.

    Y->>H: message (an inbound chat message)
    H->>S: send (id, chat_id, text)
    S->>Y: command(send, responder)
    Y->>H: result (the same id)

    H->>S: shutdown
    Note over S: The loop stops. The process exits 0.
```

The rules the SDK holds for you:

- The `hello` frame goes out before any service work. The host has a
  3-second budget for it.
- The handshake is strict. If the first frame is not a valid
  `hello_ack` with a protocol you declared, the process exits with an
  error.
- Each command that carries an id gets exactly one `result`. This is
  true also when the frame body is malformed and when your handler
  drops the responder without an answer. The host never waits out its
  30-second budget because of the SDK.
- One thread writes stdout. Frames from different threads never
  interleave.
- A frame above 4 MiB is not silently lost. A too-large `result`
  becomes an error result. Any other too-large frame becomes a `warn`.
- stdin EOF and `shutdown` are the same clean exit.

You supply two things: a `connect` implementation and a `command`
handler. Two more are optional: an `on_connected` hook that starts
inbound delivery, and a `typing` handler.

### Threads and blocking

The serve loop is synchronous. It never blocks on your service. Your
`command` handler receives a responder value. You can answer at once,
or move the responder into an async task and answer later. You choose
the async runtime. The SDK has none.

---

## 6. How an extension works

An extension declares what it contributes, and then answers tool calls.

```mermaid
sequenceDiagram
    participant H as terva host
    participant R as run loop
    participant W as dispatch worker
    participant T as your tool handler

    Note over R: Registration goes out first.<br/>The host buffers it until `ready`.
    R->>H: hello (name, version, min_protocol)
    R->>H: register_tool (one for each tool)
    R->>H: register_context
    R->>H: ready
    H->>R: hello_ack (protocol, cwd, data_dir, extension_dir)

    H->>R: tool_call (id, name, args)
    R->>W: job + a Host snapshot
    W->>T: handler(call, host)
    T-->>W: ToolResult
    W->>R: done
    R->>H: tool_result (the same id)

    H->>R: event session_start (a new cwd)
    Note over R: Host::cwd follows the workspace.

    H->>R: shutdown
    Note over R: In-flight calls finish first.
    R->>H: shutdown_ack
```

The rules the SDK holds for you:

- Registration frames go out before the handshake answer. This matches
  the Go SDK.
- A tool schema is validated at start. A schema that is not JSON, or
  that contains a raw newline, stops the process at start. It does not
  register a broken tool.
- A handler that panics answers an error result. The extension keeps
  serving.
- An unknown tool name and a malformed `tool_call` both get an error
  result. The host is never left waiting.
- A too-large tool result becomes an error result, not a lost frame.
- `shutdown` and stdin EOF both drain the in-flight calls first. Every
  `tool_call` the host sent gets its result.

Tool handlers run on a dispatch worker, not on the run loop. The
worker is FIFO, so results come back in call order. The run loop stays
the only writer on the wire. This split exists because a handler can
block on a host reply, and that reply arrives through the run loop.

### What the host gives you

The `Host` value carries the workspace directory, the extension data
directory, the extension install directory, the protocol version, and
the host version. Your handler receives a snapshot of it, taken when
the call was dispatched.

`Host` also builds the **jail**. An extension confines its file access
to the workspace and to its own directories. terva has no unjail for
extensions. The jail resolves symbolic links before the check, so a
link inside the workspace that points out of it is refused.

---

## 7. The carrier: one process, two roles

Extension protocol 5 adds a connector role. The host opens a chat
tunnel to an extension. connproto frames then ride inside extproto
`chat` envelopes.

```mermaid
graph LR
    subgraph process["one extension process"]
        runloop["extsdk run loop<br/><i>the only writer</i>"]
        worker["dispatch worker<br/><i>tool handlers</i>"]
        engine["connsdk engine<br/><i>serve_on, verbatim</i>"]
        svc["your Service"]
    end

    host["terva host"]

    host -->|"tool_call"| runloop
    runloop --> worker
    worker -->|"tool_result"| runloop
    host <-->|"chat envelopes"| runloop
    runloop <-->|"inner connproto frames"| engine
    engine --- svc
    runloop -->|"tool_result, chat, chat_down"| host
```

Facts worth knowing before you choose the carrier:

- The engine is `terva_connsdk::serve_on`, unchanged. The carrier is
  only the pump between the two wires.
- The `chat` envelope carries the inner frame as raw bytes. extproto
  never parses connproto. The inner protocol can change its version
  without any change to the outer one.
- Sessions are serial. One session is live. A new `chat_open`
  displaces a stale one.
- The role is opt-in three times: the `carrier` Cargo feature, a
  `"connector": true` line in the extension manifest, and a chat
  consumer that selects the extension by name. Installation alone
  never makes an extension a message source.
- The role needs a host at protocol 5 or above. On an older host the
  role stays dormant and the run loop reports that at handshake time.

### The cost of the carrier

The `carrier` feature is **off by default**. It links the whole
connector SDK, and the at-rest sealing in that SDK links `age`. The
dependency graph is **129 packages** with the feature and **14**
without. A tools-only extension should not pay for a role it cannot
use.

---

## 8. Secrets

The SDK has two secret stories, because the two process kinds have
different constraints.

```mermaid
graph TD
    subgraph A["Standalone connector — SealedState"]
        a1["The connector holds its own age key<br/>in its own state directory."]
        a2["Each declared value is sealed to<br/>TWO recipients: the connector, and terva."]
        a3["Undeclared values stay plaintext<br/>and readable."]
        a1 --> a2 --> a3
    end

    subgraph B["Extension — brokered verbs"]
        b1["The extension holds no key."]
        b2["The host stores each secret in its<br/>own scoped store."]
        b3["The host substitutes the scope,<br/>so nothing on the wire can forge it."]
        b1 --> b2 --> b3
    end
```

### A connector seals its own file

A connector declares JSON Pointers into its own config file. The SDK
seals the value at each declared pointer. Everything else in the file
stays plaintext, so the state stays as inspectable as before.

Four design points:

- **Dual recipient.** terva must be able to open and rotate these
  values while the connector is stopped or uninstalled. Both parties
  can open the declared values. Neither holds the other's private key.
- **The declaration is the contract.** A scan for the encryption
  marker proves what *is* sealed. It never proves what *should* have
  been. The declared paths are what let the state directory be called
  clean. A credential in a sibling file makes the declaration false.
- **The handshake is the only recipient source the host trusts.** The
  state file is writable by anything that can write the terva home. A
  recipient read from there would turn write access into future read
  access.
- **Plaintext is a real state.** A host that never ran `terva secret
  init` has no recipient. The file is then written in plaintext, as
  before, and it converts on the first save after the operator turns
  encryption on. The template reports this state out loud.

Each sealed value is bound to its own path. A ciphertext moved to
another path refuses to open.

```mermaid
sequenceDiagram
    participant C as connector
    participant F as config.json
    participant H as terva host

    C->>F: save() — seal each declared pointer<br/>to two recipients, 0600 file
    C->>H: hello with the secrets declaration<br/>(our recipient + the declared paths)
    Note over H: The host records the recipient.<br/>It can now re-seal during a key rotation,<br/>even while the connector is stopped.
    C->>F: load() — open each declared pointer<br/>with our own key
```

### An extension asks the host

An extension gets no key of its own. It calls four verbs — set, get,
delete, list — and the host stores the value in its own scoped store.

This is deliberate. An extension never runs when terva does not run.
Brokered storage also lets a key rotation reach a **stopped**
extension. A key of its own would not.

These verbs need a host at protocol 6 or above. They block on the
reply, with a 30-second timeout. An extension that cannot work without
them declares protocol 6 as its floor, and then fails at start instead
of hanging.

These verbs are for credentials the extension acquires at **runtime**,
for example an OAuth token. Config secrets already arrive opened,
through the handshake and the config-update event.

---

## 9. What the SDK guarantees

| Guarantee | Where it applies |
|---|---|
| stdout carries only frames. Diagnostics go to stderr. | both |
| One JSON object for each line. 4 MiB limit, in both directions. | both |
| A too-large inbound line is skipped in bounded memory, and the stream recovers. | both |
| A too-large outbound frame degrades loudly. It is never silently dropped. | both |
| Exactly one `result` for each command that carries an id. | connector |
| Exactly one `tool_result` for each `tool_call`, including malformed and unknown ones. | extension |
| One writer thread owns the wire. | both |
| A panicking tool handler answers an error and the process keeps serving. | extension |
| A strict handshake. The process never speaks a version it did not declare. | both |
| Shutdown drains in-flight work before the acknowledgement. | extension |
| Secret files are 0600 in 0700 directories, written by tmp-and-rename. | connector, and any process that uses `terva-env` |

---

## 10. How correctness is proved

terva's golden corpora are the oracles. Frames the SDK produces are
compared **byte for byte**. Frames the host produces are asserted on
decode.

| Layer | Oracle |
|---|---|
| `terva-wire` | Parity tests against terva's `lineframe` edge cases. |
| `terva-connproto` | terva's **published** `golden.jsonl`, vendored and driven case by case. A completeness test requires each case to be exercised in exactly one direction. |
| `terva-connsdk` | A byte-exact replay of the host's end-to-end conversation test. |
| `terva-connsdk` sealing | A tree sealed by the real **Go** SDK, committed as a fixture that this SDK opens. The reverse direction was verified against Go's loader. |
| `terva-extproto` | terva's **published** `golden.jsonl` — 89 cases over all 49 frame types, each carrying its own direction. Vendored and driven case by case. |
| `terva-extsdk` | A scripted replay suite, plus live duplex harnesses for the carrier and for the secret verbs. |

Both proto crates now read published corpora rather than transcriptions
(connproto in 0.3.1, extproto in 0.3.2). The extension fixture carries a
**direction** per frame, so the ext/host classification is read from it
rather than restated here — and its first act was to catch this SDK
emitting `"value":3.0` where terva emits `"value":3`.

---

## 11. Compatibility

| Crate | Speaks |
|---|---|
| `terva-wire` | No protocol version. It is the framing layer. |
| `terva-env` | No wire protocol. It follows host directory conventions. |
| `terva-connproto` | connproto v1..2, plus the additive `secrets` declaration in `hello`. |
| `terva-connsdk` | connproto v1..2. You declare your range. |
| `terva-extproto` | Extension protocol 1..6. |
| `terva-extsdk` | Extension protocol 1 and above. cwd-following needs 2. The carrier needs 5. The secret verbs need 6. |

When terva adds a protocol version, the matching protocol crate mirrors
it first. No consumer declares a version the SDK does not mirror.

---

## 12. Limits

The SDK grows by demand. These rows are absent because no consumer has
needed them yet:

- **Slash commands, panels, and event interceptors.** extproto models
  the frames. extsdk does not expose them.
- **`terva-ctrlproto`.** The control protocol has a much larger
  surface. It waits for a consumer.
- **An async API.** The loops are synchronous. You own your runtime.
  Async will enter when a consumer forces it.
- **crates.io.** Consumers pin a git tag on the public mirror.

---

## 13. How to start

1. Copy a template. `templates/connector` is a standalone connector
   with sealed credentials. `templates/bridge` is an extension, with or
   without the connector role.
2. Pin the SDK by tag and commit your `Cargo.lock`.

   ```toml
   [dependencies]
   terva-extsdk = { git = "https://github.com/terva-sh/terva-sdk-rust", tag = "v0.3.1" }
   ```

3. Read [CHANGELOG.md](../CHANGELOG.md) before you move a pin. It
   states what each release means for code already written against the
   previous one.

CI builds and lints both templates against the crates they demonstrate,
so neither template can rot.

---

## 14. Where to go next

| Question | Document |
|---|---|
| How is the run loop built? How do I extend it? | [architecture.md](architecture.md) |
| What changed between two tags? | [CHANGELOG.md](../CHANGELOG.md) |
| How do I copy and rename a template? | `templates/*/README.md` |
| What does one crate promise exactly? | The `lib.rs` header of that crate. |
