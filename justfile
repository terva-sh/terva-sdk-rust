# terva-sdk-rust development commands

# Optional maintainer-only release plumbing; the repo works without it.
import? 'release.just'

# The copyable templates, built and linted by CI so they cannot rot.
templates := "bridge connector"

# Run the full test suite (workspace + the template builds)
test:
    cargo test --workspace
    for t in {{templates}}; do cargo build --manifest-path "templates/$t/Cargo.toml"; done

# The CI gate: formatting, lints, locked tests, and the templates
ci:
    cargo fmt --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace --locked
    for t in {{templates}}; do \
        cargo fmt --check --manifest-path "templates/$t/Cargo.toml"; \
        cargo clippy --manifest-path "templates/$t/Cargo.toml" --all-targets -- -D warnings; \
    done
