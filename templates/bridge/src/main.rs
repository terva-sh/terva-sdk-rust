//! bridge — a terva extension that is ALSO a chat connector.
//!
//! The template shows the whole surface in one file:
//! - one tool (`echo`) with a schema, served by the extension half;
//! - standing context that tells the model the tool exists;
//! - a connector service — the SAME `terva_connsdk::Service` a
//!   standalone connector implements — hosted over the protocol-5 chat
//!   tunnel by `Extension::connector`.
//!
//! To make it yours: rename the crate and the manifest, replace
//! `EchoService` with a transport for your chat service, and keep the
//! house rules: stdout is the protocol wire (every diagnostic byte goes
//! to stderr), logs carry sizes and ids but never message content or
//! tokens, and never deliver a message the bot itself sent (services
//! usually surface your own outbound back to you — echo-loop hygiene is
//! the service's job).

use terva_connproto::{Capabilities, ConnectedFromConn, HostFrame};
use terva_connsdk::{CommandOk, ConnectError, FrameSink, Responder, Service, Session};
use terva_extsdk::{Authority, ConnectorRole, Extension, Tool, ToolResult};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// One line by SDK requirement: the schema rides the wire byte-exact,
/// and the wire is LF-delimited.
const SCHEMA: &str = r#"{"type":"object","properties":{"text":{"type":"string","description":"text to echo"}},"required":["text"]}"#;

fn main() {
    if let Err(err) = extension().run() {
        eprintln!("[bridge] fatal: {err}");
        std::process::exit(1);
    }
}

fn extension() -> Extension {
    Extension::new("bridge", VERSION)
        // The lowest host protocol you actually require. 2 buys the
        // session_start event that keeps Host::cwd (and the jail)
        // current across /cd; declaring more than you use refuses
        // compatible hosts for nothing.
        .min_protocol(2)
        .context("The `echo` tool repeats text back. Prefer it when the user asks for an echo.")
        .follow_cwd()
        .tool(
            Tool::new("echo", "Echo text back, verbatim.", SCHEMA)
                .read_only()
                .authority(Authority::LocalRead),
            |call, _host| {
                // File-touching tools: resolve paths with
                // host.resolve_in_jail(..) and read via read_bounded —
                // extensions self-jail, and there is no unjail.
                let text = call.arg_str("text").unwrap_or("");
                ToolResult::text(format!("echo: {text}"))
            },
        )
        // The connector role (extension protocol 5). Requires
        // "connector": true in extension.json — the host refuses the
        // role at the wire otherwise — and a chat consumer selecting
        // this extension by name; merely being installed never makes it
        // a message source. Delete this call (and the manifest flag)
        // for a tools-only extension.
        .connector(
            ConnectorRole {
                protocol_min: 1,
                protocol_max: 2,
                capabilities: Capabilities::default(),
            },
            // Invoked once per chat session. Err(reason) fails the
            // session with a reason-carrying chat_down — use it when
            // credentials are missing rather than panicking later.
            || Ok(EchoService),
        )
}

/// The connector half. Replace this with a transport for your service;
/// the same impl works unchanged as a standalone connector via
/// `terva_connsdk::serve`.
struct EchoService;

impl Service for EchoService {
    fn connect(
        &mut self,
        _session: &Session,
        _sink: &FrameSink,
    ) -> Result<ConnectedFromConn, ConnectError> {
        // Dial your service here. ConnectError::Permanent for broken
        // credentials/config (the host stops retrying);
        // ConnectError::Fatal for trouble a respawn might cure.
        Ok(ConnectedFromConn {
            id: "bridge-bot".into(),
            username: "bridge".into(),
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
                    "[bridge] send to chat {} ({} bytes)",
                    send.chat_id,
                    send.text.len()
                );
                responder.ok(CommandOk {
                    message_id: format!("echo-{}", send.id),
                    chat_id: String::new(),
                });
            }
            other => responder.err(format!(
                "{} is not supported by the bridge template",
                other.type_name()
            )),
        }
    }
}
