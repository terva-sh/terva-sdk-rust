# bridge — the terva extension+connector template

A ready-to-copy terva **extension** that is also a **chat connector**
(the protocol-5 carrier): one `echo` tool, standing context, and a stub
connector service, all in one `src/main.rs`. Copy the directory, then:

1. **Rename**: the crate in `Cargo.toml` (both `name` and the `[[bin]]`
   name), the binary path in `run.sh`, and the `name` in
   `extension.json`. Keep the three versions in lockstep.
2. **Pin the SDK**: swap the path dependencies in `Cargo.toml` for the
   commented `git`+`tag` twins (path deps only resolve inside the SDK
   repo). For an SSH remote add `[net] git-fetch-with-cli = true` to
   `.cargo/config.toml`. Commit your `Cargo.lock` (remove it from
   `.gitignore`) so `--locked` builds are reproducible.
3. **Make it yours**: replace `EchoService` with a transport for your
   chat service — the same `terva_connsdk::Service` works unchanged as
   a standalone connector — and the `echo` tool with your tools. A
   tools-only extension deletes the `.connector(..)` call and the
   `"connector": true` manifest flag; a connector-only process starts
   from [`../connector`](../connector) instead, which serves the same
   `Service` through `terva_connsdk::serve` and shows the sealed-state
   handling a standalone connector needs.

Try it in a scratch session:

```bash
terva --ext . --cwd /tmp/scratch
```

The chat side activates only when a chat consumer selects the extension
by name (`terva bot run --connector bridge`, or the TUI's `/connect`) —
being installed never makes it a message source.

House rules the template already follows — keep them: stdout is the
protocol wire and every diagnostic goes to stderr; logs carry ids and
sizes, never message content or tokens; secrets are written 0600 in
0700 dirs (see `terva-env`); file-touching tools resolve through the
jail; and never deliver a message the bot itself sent.
