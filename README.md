# terva-sdk-rust

A **Rust SDK for [terva](https://terva.sh) external processes**: the
protocol crates and author-side runtimes for terva **connectors**
(connproto) and **extensions** (extproto), so a Rust connector or
extension starts from a conformant wire instead of hand-rolling one.

Extracted from the two Rust implementations that proved the patterns —
terva-conn-matrix (the Matrix connector) and
[terva-ext-index](https://github.com/terva-sh/terva-ext-index) (the
tree-sitter outline extension) — and grown by demand, not speculation.

**Status: P1-P8 landed** — the wire, env, and connproto/connsdk crates
are extracted with their conformance suites (the mirrored golden corpus
and the byte-exact host-conversation replay), **terva-conn-matrix
runs on them** (verified by its hermetic suite and eight-scenario live
harness), terva-extproto mirrors the full protocol 1..5 vocabulary with
its own golden suite, terva-extsdk serves the extension MVP (tools,
standing context, cwd-following, jail) with a replay-style run-loop
suite, **terva-ext-index runs on it**, the **protocol-5 connector
carrier** composes the two halves (`Extension::connector` hosts the
standalone connsdk engine over the `chat` envelope tunnel, proven
end-to-end by a duplex live-conversation suite), and the release model
below is in effect: consumers pin by tag, the
[bridge template](templates/bridge) seeds new projects.

## Crates

```
crates/
  terva-wire       — LF-JSON framing: 4 MiB cap, CRLF tolerance, bounded
                     oversize drain; byte-parity with terva's lineframe
  terva-env        — terva home/state-dir resolution, 0600/0700 atomic
                     persistence, the stderr panic hook
  terva-connproto  — connproto v1..2 frame types, golden-tested against
                     the host corpus (byte-exact encode / tolerant decode)
  terva-connsdk    — the connector serve loop: Service trait, Responder
                     (exactly one result per command, enforced by Drop),
                     FrameSink single-writer discipline, strict handshake,
                     malformed-command envelope recovery
  terva-extproto   — extproto frame types (protocol 1..5), golden-tested;
                     the chat-tunnel envelope carries connproto frames
                     verbatim (RawValue — provably unperturbed bytes)
  terva-extsdk     — the extension runtime: Extension builder (tools,
                     standing context, cwd-following, min-protocol),
                     Host dirs, the self-Jail discipline, ToolResult,
                     panic-isolated dispatch, oversize degradation —
                     and the protocol-5 connector carrier: one process
                     that is also a chat connector, hosting the
                     connsdk engine over the `chat` envelope tunnel
templates/
  bridge           — a ready-to-copy extension+connector project (one
                     tool, standing context, a stub connector service)
```

One protocol family, one wire, composed: `Extension::connector` hosts
the SAME `terva_connsdk::Service` a standalone connector implements, so
a connector moves between the two packagings by swapping a few lines of
`main`. Planned: `terva-ctrlproto` (later).

## Protocol compatibility

Each crate states its contract in its own docs; the summary:

| crate | speaks | oracle |
|---|---|---|
| terva-wire | protocol-agnostic framing (4 MiB cap) | `packages/lineframe` |
| terva-env | host env conventions, no wire protocol | `envcompat` / `privfs` |
| terva-connproto | connproto **v1..2**, plus the additive hello `secrets` declaration | `connproto_test.go` goldens, mirrored |
| terva-connsdk | serves connproto **v1..2** (range via `ServeConfig`); `SealedState` seals the connector's own state (enc:age:v2, dual-recipient), bytes via `load`/`save` or a config type via `load_as`/`save_as` | the host-conversation replay + a Go-sealed interop fixture (both directions verified) |
| terva-extproto | extension protocol **1..6** vocabulary | `extproto_test.go` goldens, mirrored |
| terva-extsdk | extension protocol **≥ 1** (declare a floor with `min_protocol`; cwd-following needs ≥ 2; the connector carrier activates only on hosts ≥ 5; the brokered secret verbs need ≥ 6 and fail fast below it) | replay + duplex carrier and secrets suites |

When terva bumps a protocol, the matching proto crate re-mirrors before
any consumer declares the new version.

## Consuming the SDK

**Pin for release, path for development.** Releases are annotated
`vX.Y.Z` tags; all crates version in lockstep. Pin the tag and commit
your `Cargo.lock` so `--locked` builds are reproducible:

```toml
[dependencies]
terva-extsdk = { git = "https://github.com/terva-sh/terva-sdk-rust", tag = "v0.1.0" }
```

For an SSH remote, cargo needs the git CLI for fetching — put this in
your project's `.cargo/config.toml`:

```toml
[net]
git-fetch-with-cli = true
```

To co-develop against a local checkout without touching the pin, add a
temporary `[patch]` (drop it — and the `Cargo.lock` churn — before
committing):

```toml
[patch."https://github.com/terva-sh/terva-sdk-rust"]
terva-extsdk = { path = "/path/to/terva-sdk-rust/crates/terva-extsdk" }
```

New projects: copy [`templates/bridge`](templates/bridge) — a working
extension+connector skeleton wired for this model.

## Development

Needs Rust (stable) and [just](https://github.com/casey/just).

```bash
just test    # cargo test --workspace (+ the template build)
just ci      # fmt --check + clippy -D warnings + locked tests + template
```

Day-to-day history lives on an internal `main`; the phase plan
(`PLAN.md`) and release plumbing are maintainer-only and are not part
of the public tree. Only curated `release` branches reach this mirror.

## Conformance

The Go golden tables in terva (`connproto_test.go`, `extproto_test.go`)
are the oracles. Frames this SDK produces are asserted **byte-exact**
against them; frames the host produces are asserted on decode. The
corpus currently contains no `<`, `>`, `&` bytes, which is what makes
byte-equality with Go's HTML-escaping encoder hold — tracked upstream
with terva as a published-fixture proposal.

## License

[MIT](LICENSE)
