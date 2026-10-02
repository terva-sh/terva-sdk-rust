# Changelog

All crates version in **lockstep**: one `vX.Y.Z` tag moves every crate,
and a consumer pins that one tag. While the API settles at 0.x, a patch
bump is additive and a minor bump may break.

This file is the release narrative for people pinning those tags — what
changed, and what it means for code already written against the previous
one. It is deliberately self-contained: the internal phase plan is not
part of the published tree, so nothing here points at it.

## 0.4.0 — parent context for thread admission (2026-10-01)

The wire additions are compatible with older hosts. Rust callers that construct
`MessageFromConn` with a struct literal must add `parent_chat_id` and
`parent_chat_kind`, or use its default values.
Callers that construct `RegisterToolFromExt` must also add `display: None`
unless they supply tool-card display hints.

- `MessageFromConn` carries the containing chat id and kind for a thread.
- `FrameSink` sends those fields only after both peers negotiate
  `chat_parents` on protocol 2. Older hosts receive the previous frame shape.
- The connector and bridge template tag examples use this release.
- The extension protocol preserves optional tool-card display hints and
  matches the host's current golden corpus.

- **`terva-extproto`'s compatibility statement reads 1..6.** Its module
  header opened with "versions 1..5" and repeated that under Protocol
  compatibility, while the crate has modelled the protocol-6 secret verbs
  since 0.2.0. Every other source in the tree, including the protocol
  history three lines below it, already said 6.

## 0.3.4 — the typing stop signal (2026-08-31)

Additive; nothing written against 0.3.3 changes.

- **`TypingFromHost` gains `active: Option<bool>`** — terva's typing stop
  (its feature `typing_stop`, terva #863). Absent means the plain pulse
  every connector already handles; `Some(false)` is one stop sent after
  each reply, to a connector that declared the feature and to no other
  — a connector that never learned the field would read the stop as one
  more start and lengthen exactly the tail it exists to cut. The
  `Service::typing` hook is unchanged: it already receives the whole
  frame, so a connector reads the field there and declares
  `"typing_stop"` in its `features` when it acts on it. Serialized only
  when set, so the crate's own encoding of the frame is byte-identical
  for the old case.
- **Refreshed the vendored corpus** from terva `60bc74aa`: one new case,
  `typing stop`, classified and decoded like the rest.

## 0.3.3 — the connproto corpus carries a direction (2026-08-27)

Test-only; no API or wire change. Nothing you have written against 0.3.2
needs to move.

- **Refreshed `terva-connproto`'s vendored corpus** from terva
  `d83f651a`. Its envelope gained a `dir` field per line —
  `conn_to_host` or `host_to_conn` — so it now matches the shape the
  extproto corpus already published in 0.3.2. One envelope across both
  protocols: a consumer speaking each needs one loader, not two.
  - Every `{name, frame}` pair is **unchanged** upstream; only the
    envelope grew. The suite reads direction off `name`/`frame` and is
    parse-tolerant of the new key, so all twelve tests passed untouched
    — including the drift check, which is what that check existed for.
- **Not yet consumed.** `terva-connproto` still derives the conn/host
  split by round-tripping each frame through its own types rather than
  reading `dir`. That is deliberate for this release: asserting the two
  **agree** is strictly stronger than either alone — it would catch a
  frame modelled on the wrong side, which round-tripping against
  ourselves cannot — and it deserves its own change rather than riding
  along with a data refresh. The reasoning is recorded in
  `crates/terva-connproto/tests/golden.rs` where the classification is
  explained.

> Refreshing a vendored corpus, note that `just golden-drift` compares
> against whatever the sibling terva checkout currently holds. Pull terva
> first — a stale checkout reports drift against the copy it still has,
> which reads exactly like a bad vendored copy and is not one.

## 0.3.2 — extproto conformance reads terva's published corpus (2026-08-04)

- **`terva-extproto` now drives its conformance suite from terva's
  published `golden.jsonl`** (terva `1d922ae1`), vendored into
  `tests/testdata/`, the same model 0.3.1 applied to connproto. The
  extension fixture reports a **direction** per frame — `ext_to_host`,
  `host_to_ext`, or `both` for the `chat` tunnel envelope each side
  emits — so this crate reads the classification instead of hardcoding
  it.
  - **89 cases over all 49 frame types**, against the 41-case sample the
    old hand-mirror was copied from. The protocol-6 secret verbs and the
    entire widget vocabulary previously had no coverage at all.
- **Fixed: whole floats now serialize the way Go does.** A meter widget
  with `value: 3.0` emitted `"value":3.0`; terva emits `"value":3`. Both
  are the same JSON number and every decoder reads either, so nothing
  was broken on the wire — but an SDK whose frames differ from the
  host's own is a difference someone eventually has to explain. The old
  suite could not have caught it: it had no widget cases.
- **The ext→host payload structs gained `Deserialize`.** Additive, and
  what lets the suite round-trip a published frame through this crate's
  types rather than hand-constructing 54 values. Useful in its own right
  for anything reading an extension's output — a test harness, or a Rust
  host.

## 0.3.1 — connproto conformance reads terva's published corpus (2026-08-04)

Test-only; no API or wire change.

- **`terva-connproto` now drives its conformance suite from terva's
  published `golden.jsonl`**, vendored into `tests/testdata/`, instead
  of Rust literals transcribed out of Go source. terva published that
  fixture *because* transcriptions drift silently, and this crate was
  the transcription it had in mind.
  - All **45** cases are exercised, against the 12 hand-written
    functions' subset.
  - A completeness test requires every case to be classified in
    **exactly one** direction — encoded by us or parsed as a host frame
    — so a frame type added upstream fails the suite instead of sitting
    unexercised.
  - Encode cases round-trip through our types and compare bytes, which
    pins shape rather than values: key order, a field terva emits that
    we do not model, and any `omitempty` divergence all fail. Verified
    by probe, one mutation at a time, not by a green suite.
- The `<`/`>`/`&` escaping caveat that shipped in this README from the
  beginning is **closed**. terva guards its corpus against acquiring
  one, so byte-equality with Go's HTML-escaping encoder holds by
  construction; the same guard runs on this side against the vendored
  copy.
- **`terva-extproto` is unchanged and still a hand-mirror** — nothing is
  published for the extension protocol yet, so it keeps the drift risk
  connproto just shed.

## 0.3.0 — the carrier is opt-in (2026-08-04)

**Breaking, for extensions that carry a connector.** Everything else is
unaffected, and most consumers get a much smaller build for free.

- **`Extension::connector` and `ConnectorRole` now require the
  `carrier` feature**, which is **off by default**. It links the whole
  connector SDK, and connsdk's at-rest sealing links `age` behind it:
  terva-extsdk's dependency graph is **129 packages** with the feature
  and **14** without. Every tools-only extension was paying for a role
  it could not use.

  If you call `Extension::connector`, add the feature:

  ```toml
  terva-extsdk = { git = "…", tag = "v0.3.0", features = ["carrier"] }
  ```

  Anything that does not is already done — rebuild and watch the
  compile time.
- Wire behavior is unchanged in both configurations. Without the
  feature, a `chat_open` still gets a `chat_down` naming the reason,
  so a host that sends one anyway (it has no reason to: `chat_open`
  follows a `register_connector` that is never emitted) is never left
  waiting.
- The test suite runs **both ways** round the feature now. A feature
  only ever exercised in one position is a feature that breaks the
  first time someone puts it in the other.

Also in this release, and not breaking anything:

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
