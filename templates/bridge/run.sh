#!/usr/bin/env bash
# bridge launcher. terva executes the manifest's `exec` verbatim — it
# never compiles Rust — so this wrapper builds the release binary when
# sources are newer, then execs it.
#
# IMPORTANT: stdout is the protocol wire. Every byte of build chatter
# goes to stderr (terva captures it to $TERVA_HOME/logs/); one stray
# stdout write corrupts the JSON stream.
set -euo pipefail
cd "$(dirname "$0")"

bin="target/release/terva-bridge"

needs_build() {
	[ -x "$bin" ] || return 0
	if [ -n "$(find src -name '*.rs' -newer "$bin" -print -quit 2>/dev/null)" ]; then
		return 0
	fi
	[ Cargo.toml -nt "$bin" ] && return 0
	return 1
}

if needs_build; then
	echo "[bridge] building $bin…" >&2
	cargo build --release >&2
fi

exec "$bin" "$@"
