# echo — the standalone terva connector template

A ready-to-copy terva **chat connector**: its own process, its own
`connector.json`, the four verbs terva invokes, and — the part this
template exists for — **credentials sealed at rest and declared in the
handshake**. All in one `src/main.rs`.

For a connector packaged as an *extension* instead (one process that is
both, the protocol-5 carrier), copy [`../bridge`](../bridge). The
`Service` impl is identical between the two; only `main` differs.

## Copy it

1. **Rename**: the crate in `Cargo.toml` (both `name` and the `[[bin]]`
   name), the binary path in `run.sh`, `NAME` in `src/main.rs`, and
   `name` in `connector.json`. The manifest name and `NAME` **must**
   match — it decides the state directory and the sealing scope.
2. **Pin the SDK**: swap the path dependencies in `Cargo.toml` for the
   commented `git`+`tag` twins (path deps only resolve inside the SDK
   repo). For an SSH remote add `[net] git-fetch-with-cli = true` to
   `.cargo/config.toml`. Commit your `Cargo.lock` (remove it from
   `.gitignore`) so `--locked` builds are reproducible.
3. **Make it yours**: replace `EchoService` with a transport for your
   chat service, and put your real config fields in `Config`.

Then install it into a terva home and configure it:

```bash
terva bot link "$(pwd)/connector.json"
terva bot setup echo      # or: ./run.sh setup
terva bot status echo
```

## Secrets: the one thing to get right

Every credential lives at a **declared path inside the declared file**.
`SECRET_PATHS` lists those paths; `ServeConfig.secrets` declares them in
the handshake, along with this connector's public recipient.

That declaration is not paperwork. Scanning a file for the encryption
marker can only prove what *is* sealed, never what *should* have been —
so the declaration is what lets the state directory be called **clean**
rather than merely unscanned, and the host's per-read gate trusts it. A
token kept in a sibling file is therefore not "outside the scheme": it
makes the declaration a lie by omission and leaves a plaintext secret in
a directory the host has been told is clean.

Three consequences worth knowing before you edit this file:

- **Add the path when you add the field.** Declaring a path you do not
  write yet costs nothing; acquiring a credential later under an
  undeclared path silently leaves it plaintext.
- **The handshake is the only recipient source the host trusts.** Your
  state file is writable by anything that can write `$TERVA_HOME`, so a
  recipient read from there would turn write access into future read
  access. Sealing is dual-recipient (your key and terva's) precisely so
  terva can re-seal during a key rotation while your connector is
  stopped, without either side holding the other's private key.
- **Plaintext is a real state, so report it.** On a host that has never
  run `terva secret init` there is no recipient to seal to, and the file
  is written plaintext exactly as it would have been before. `setup` and
  `status` say so out loud. A connector that stays quiet when sealing is
  off teaches its operator that plaintext is normal.

`setup` can seal before the connector has ever spoken to a host: terva's
recipient is a public key at a known path, so there is nothing to
negotiate first.

## House rules the template already follows

Keep them: during `run`, stdout is the protocol wire and every
diagnostic goes to stderr (`setup` and `status` run without a host, so
there stdout is the operator); logs carry ids and sizes, never message
content or tokens; state is written 0600 in 0700 dirs; commands are
answered exactly once — the `Responder` enforces it by `Drop`, so never
block the serve loop on network; and never deliver a message the bot
itself sent.
