# Changelog

All crates version in **lockstep**: one `vX.Y.Z` tag moves every crate,
and a consumer pins that one tag. While the API settles at 0.x, a patch
bump is additive and a minor bump may break.

This file is the release narrative for people pinning those tags — what
changed, and what it means for code already written against the previous
one. It is deliberately self-contained: the internal phase plan is not
part of the published tree, so nothing here points at it.

## Unreleased

No crate changes, so no tag: pinning v0.2.1 gets you all of the code
below already. Published to the mirror because a template is copied by
browsing, not by pinning.

- **`templates/connector`** — a copyable **standalone** connector: the
  four verbs terva invokes, and credentials sealed at rest *and*
  declared in the handshake. `templates/bridge` is the extension shape
  and its carried connector role deliberately declares no sealed state,
  so `SealedState` had no worked example until now.
- Both templates are built and linted by CI against the crates they
  demonstrate, so neither can rot.
- README: the prose above the compatibility table had not been updated
  when protocol 6 and the sealing work landed, and the consuming
  example pinned a tag two releases old.

## 0.2.1 — the typed SealedState pair (2026-08-04)

Additive; nothing written against 0.2.0 changes.

- **`SealedState::load_as` / `save_as`** — the config-type half of the
  byte-level `load`/`save`, since every connector deserializes those
  bytes anyway. Two things they do beyond wrapping `serde_json`:
  - `load_as`'s error reports a position and **not** serde's message.
    By the time it parses, the document holds *opened* secrets, and
    serde's type errors quote the value they choked on — a config schema
    change must not turn a connector's error log into the leak the
    sealing exists to prevent.
  - `save_as` refuses a non-object up front. `save` inherits an
    asymmetry from the Go SDK (the plaintext path normalizes anything,
    the sealing path insists on an object), so an array would write
    happily on a host without at-rest encryption and fail on one with
    it. Discovering that at the moment encryption is turned on is the
    worst available time.
- `serde` joins terva-connsdk's direct dependencies for those two
  bounds. It was already in the graph via `serde_json`, so nothing new
  compiles.

## 0.2.0 — secrets at rest (2026-08-04)

Mirrors terva's secrets-at-rest work: a component's own credentials stay
readable to the component and to terva, and to nobody else — without
either party holding the other's private key.

- **terva-connproto**: the additive hello `secrets` declaration
  (`SecretsDecl { recipient, paths }`). No protocol bump; connproto is
  still v1..2. The handshake is the *only* recipient source the host
  trusts — a state file is writable by anything that can write the terva
  home, so trusting a recipient from one would turn write access into
  future read access.
- **terva-connsdk**: `SealedState` — per-value sealing of a standalone
  connector's own config. Declared JSON Pointers are sealed to two
  recipients (the connector's own key, minted on first sealed save, and
  terva's public recipient); everything else in the file stays plaintext
  and inspectable. Each value is **bound** to its path, so a ciphertext
  moved elsewhere in the file refuses to open. A host with no recipient
  configured gets plaintext exactly as before, converting on the first
  save after encryption is turned on.
- **terva-extproto**: protocol **6** — `secret_set` / `secret_get` /
  `secret_delete` / `secret_list`, answered by `secret_ack` /
  `secret_value` / `secret_keys`.
- **terva-extsdk**: `Host::secret` / `set_secret` / `delete_secret` /
  `secret_keys`. Blocking with a 30 s timeout, absent reads as
  `Ok(None)`, and a host below protocol 6 fails fast instead of hanging
  (declare the floor with `min_protocol(6)`). Extensions get the broker
  rather than a key of their own: an extension never runs when terva
  does not, and brokered storage still reaches a *stopped* extension
  during a rotation.
  - **Behavioral note for extension authors**: tool handlers no longer
    run on the run-loop thread. A handler that blocks on a secret
    request would otherwise be standing on the thread that must route
    its reply, so dispatch moved to a FIFO worker. The loop remains the
    single writer, results are still emitted in call order, and both
    shutdown and EOF drain in-flight calls.

Cross-language interop is verified in **both** directions against the Go
SDK, not inferred from the format: a Go-sealed tree is committed as a
fixture this SDK opens, and the reverse was checked against Go's loader.

## 0.1.0 — the first pinnable release (2026-08-03)

The extraction, from the two Rust implementations that proved the
patterns: a Matrix connector and a tree-sitter outline extension.

- **terva-wire** — LF-JSON framing: 4 MiB cap, CRLF tolerance, bounded
  oversize drain.
- **terva-env** — terva home and state-dir resolution, 0600/0700 atomic
  persistence, the stderr panic hook.
- **terva-connproto** / **terva-connsdk** — connproto v1..2 frame types
  against the mirrored golden corpus, and the connector serve loop:
  `Service`, `Responder` (exactly one result per command, enforced by
  `Drop`), single-writer `FrameSink`, strict handshake, malformed-command
  envelope recovery.
- **terva-extproto** / **terva-extsdk** — the extension protocol 1..5
  vocabulary and runtime: the `Extension` builder (tools, standing
  context, cwd-following, min-protocol), `Host` dirs, the self-`Jail`
  discipline, `ToolResult`, panic-isolated dispatch, oversize
  degradation.
- **The protocol-5 connector carrier** — `Extension::connector` hosts
  the same `terva_connsdk::Service` a standalone connector implements,
  so a connector moves between the two packagings by swapping a few
  lines of `main`.
- **The release model** — pin by tag, path-depend for co-development,
  and a copyable template.
