# terva-sdk-rust development commands

# Optional maintainer-only release plumbing; the repo works without it.
import? 'release.just'

# Run the full test suite (workspace + the template build)
test:
    cargo test --workspace
    cargo build --manifest-path templates/bridge/Cargo.toml

# The CI gate: formatting, lints, locked tests, and the template
ci:
    cargo fmt --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace --locked
    cargo fmt --check --manifest-path templates/bridge/Cargo.toml
    cargo clippy --manifest-path templates/bridge/Cargo.toml --all-targets -- -D warnings
