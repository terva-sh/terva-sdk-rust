//! echo — a standalone terva chat connector, and the template for one.
//!
//! The whole surface in one file:
//! - the four verbs terva invokes (`run`, `setup`, `status`,
//!   `configured`), dispatched on the last argv entry;
//! - a config whose secret values are **sealed at rest** and **declared
//!   in the handshake** — the part that is easy to get subtly wrong;
//! - a `terva_connsdk::Service`, which is the same trait the protocol-5
//!   carrier hosts, so this connector can also be packaged as an
//!   extension (see `templates/bridge`) by swapping a few lines of
//!   `main`.
//!
//! To make it yours: rename the crate and the manifest, replace
//! `EchoService` with a transport for your chat service, and keep the
//! house rules: stdout is the protocol wire during `run` (every
//! diagnostic byte goes to stderr), logs carry sizes and ids but never
//! message content or tokens, and never deliver a message the bot
//! itself sent.
//!
//! # The part worth reading twice
//!
//! Every credential this connector holds lives at a **declared path
//! inside the declared file**. [`SECRET_PATHS`] is what lets the state
//! directory be called *clean* rather than merely unscanned: scanning
//! for the encryption marker can only prove what IS sealed, never what
//! SHOULD have been. The host reads that declaration from the handshake
//! and earns the directory its agent-readability from it — so a token
//! stashed in a sibling file would not be "outside the scheme", it
//! would make the declaration a lie by omission, and leave a plaintext
//! secret in a directory the host had been told was clean.

use std::io::{self, Write};
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use terva_connproto::{Capabilities, ConnectedFromConn, HostFrame};
use terva_connsdk::{
    serve, CommandOk, ConnectError, FrameSink, Responder, SealedState, ServeConfig, Service,
    Session,
};

/// The registered connector name. It decides the state directory
/// (`$TERVA_HOME/connectors/<name>/`) and the sealing scope, and it
/// must match `connector.json`.
const NAME: &str = "echo";

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// JSON Pointers to every secret value in `config.json`. Declare a path
/// even if you do not write it yet — an absent path costs nothing,
/// while acquiring a credential later under an undeclared path would
/// silently leave it plaintext.
const SECRET_PATHS: [&str; 1] = ["/access_token"];

/// Everything this connector persists. One file, because the
/// declaration can only vouch for what is in it.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    service_url: String,
    /// Sealed at rest — see [`SECRET_PATHS`].
    access_token: String,
}

/// The sealed state: the file, this connector's own key, and the
/// declared paths. Cheap to build; hand the same value to `ServeConfig`
/// so what is sealed and what is declared can never drift apart.
fn sealed() -> SealedState {
    SealedState::new(NAME, SECRET_PATHS)
}

/// Reads `config.json` with every declared secret opened.
///
/// `#[serde(default)]` on [`Config`] is load-bearing: a connector that
/// has never been configured loads from an empty document.
fn load() -> io::Result<Config> {
    sealed().load_as()
}

/// Writes `config.json` with every declared secret sealed, 0600 in a
/// 0700 directory, atomically.
///
/// On a host that has never run `terva secret init` there is no
/// recipient to seal to, so the file is written plaintext exactly as it
/// would have been before — and converts on the first save after
/// encryption is turned on. Degrading loudly is `status`'s job, below.
fn save(config: &Config) -> io::Result<()> {
    sealed().save_as(config)
}

fn main() -> ExitCode {
    terva_env::install_panic_hook(NAME);
    // terva invokes the manifest's `exec` with the verb last.
    let verb = std::env::args().next_back().unwrap_or_default();
    let outcome = match verb.as_str() {
        "run" => run(),
        "setup" => setup(),
        "status" => status(),
        // The exit status IS the answer for this one.
        "configured" => {
            return match load() {
                Ok(config) if !config.access_token.is_empty() => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            }
        }
        other => Err(io::Error::other(format!(
            "unknown verb {other:?} (expected run, setup, status, or configured)"
        ))),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[{NAME}] {err}");
            ExitCode::FAILURE
        }
    }
}

/// `run` is the protocol session: stdin and stdout are the wire from
/// here on, and every diagnostic must go to stderr.
fn run() -> io::Result<()> {
    let config = load()?;
    serve(
        &ServeConfig {
            name: NAME.to_string(),
            version: VERSION.to_string(),
            protocol_min: 1,
            protocol_max: 2,
            capabilities: Capabilities {
                max_text_len: 4096,
                ..Default::default()
            },
            // Declaring the sealed state is what lets terva re-seal this
            // file during a key rotation without ever holding our key —
            // it learns our recipient here and ONLY here. A recipient
            // read out of the state file instead would turn "can write
            // $TERVA_HOME" into "can read everything written from now
            // on". The declaration stays silent until a key exists.
            secrets: Some(sealed()),
        },
        EchoService {
            configured: !config.access_token.is_empty(),
        },
    )
}

/// `setup` runs with NO host: there is no wire, so stdout is free to
/// talk to the operator. It must be able to seal without ever having
/// connected — which works because terva's recipient is a public key at
/// a known path, readable before any handshake.
fn setup() -> io::Result<()> {
    let mut config = load()?;
    config.service_url = prompt("service url", &config.service_url)?;
    // A real connector reads a secret without echoing it (`rpassword`
    // is the usual choice); kept out of the template to leave it with
    // one dependency you can see the point of.
    config.access_token = prompt("access token", "")?;
    save(&config)?;

    println!("saved {}", sealed().path().display());
    match sealed().clean() {
        Ok(()) => println!("secrets are sealed at rest"),
        Err(err) => println!(
            "secrets are PLAINTEXT ({err}) — this host has no recipient configured; \
             run `terva secret init` and re-run setup to convert"
        ),
    }
    Ok(())
}

/// `status` prints the SHAPE and never a secret. Note that it reports
/// the at-rest state honestly rather than reassuringly: a connector
/// that says nothing when sealing is off teaches its operator that
/// plaintext is normal.
fn status() -> io::Result<()> {
    let config = load()?;
    println!("connector   : {NAME} {VERSION}");
    println!("service url : {}", dash_if_empty(&config.service_url));
    println!(
        "access token: {}",
        if config.access_token.is_empty() {
            "—"
        } else {
            "set (masked)"
        }
    );
    println!("state file  : {}", sealed().path().display());
    match sealed().clean() {
        Ok(()) => println!("at rest     : sealed"),
        Err(err) => println!("at rest     : PLAINTEXT ({err})"),
    }
    Ok(())
}

fn prompt(label: &str, current: &str) -> io::Result<String> {
    if current.is_empty() {
        print!("{label}: ");
    } else {
        print!("{label} [{current}]: ");
    }
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let line = line.trim();
    Ok(if line.is_empty() {
        current.to_string()
    } else {
        line.to_string()
    })
}

fn dash_if_empty(s: &str) -> &str {
    if s.is_empty() {
        "—"
    } else {
        s
    }
}

/// The service half. Replace this with a transport for your chat
/// service; the same impl is what `Extension::connector` hosts if you
/// later package this as an extension instead.
struct EchoService {
    configured: bool,
}

impl Service for EchoService {
    fn connect(
        &mut self,
        _session: &Session,
        _sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError> {
        // Dial your service here. Permanent for broken credentials or
        // config — the host stops retrying, which is what you want when
        // no amount of restarting will help. Fatal for trouble a
        // respawn might cure.
        if !self.configured {
            return Err(ConnectError::Permanent(
                "not configured — run the `setup` verb".into(),
            ));
        }
        Ok(ConnectedFromConn {
            id: "echo-bot".into(),
            username: "echo".into(),
        })
    }

    fn on_connected(&mut self, _session: &Session, _sink: &FrameSink) {
        // Start inbound delivery here, never from connect() —
        // deliveries must not precede `connected` on the wire. Spawn
        // your receive loop with a FrameSink clone and deliver inbound
        // messages via sink.send(ConnFrame::Message(..)); stage
        // attachment files under session.data_dir.
    }

    fn command(
        &mut self,
        command: HostFrame,
        _session: &Session,
        _sink: &FrameSink,
        responder: Responder,
    ) {
        // Never block the serve loop on network: spawn, move the
        // responder into the task, and answer there. Exactly one answer
        // per command — the Responder enforces it by Drop.
        match command {
            HostFrame::Send(send) => {
                eprintln!(
                    "[{NAME}] send to chat {} ({} bytes)",
                    send.chat_id,
                    send.text.len()
                );
                responder.ok(CommandOk {
                    message_id: format!("echo-{}", send.id),
                    chat_id: String::new(),
                });
            }
            other => responder.err(format!(
                "{} is not supported by the echo template",
                other.type_name()
            )),
        }
    }
}
