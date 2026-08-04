//! Drives `Extension::run_on` through scripted host conversations and
//! asserts the extension side of the wire — the extsdk analog of
//! connsdk's replay suite.

use std::io::Cursor;

use terva_extsdk::{Authority, Extension, Tool, ToolResult};

const HELLO_ACK: &str = r#"{"type":"hello_ack","protocol_version":5,"zot_version":"1.2.3","terva_version":"1.2.3","provider":"anthropic","model":"m","cwd":"/work","extension_dir":"/x","data_dir":"/d"}"#;

fn greeter() -> Extension {
    Extension::new("greet", "1.0.0")
        .min_protocol(2)
        .context("Prefer `greet`.")
        .follow_cwd()
        .tool(
            Tool::new("greet", "Greet someone", r#"{"type":"object"}"#)
                .authority(Authority::LocalRead)
                .read_only()
                .essential(),
            |call, host| {
                let name = call.arg_str("name").unwrap_or("world");
                let cwd = host
                    .cwd()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                ToolResult::text(format!("hello, {name} (from {cwd})"))
            },
        )
}

/// Run a scripted conversation; returns the emitted frames as JSON values.
fn converse(ext: Extension, host_lines: &[&str]) -> Vec<serde_json::Value> {
    let input = host_lines
        .iter()
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    let mut output = Vec::new();
    ext.run_on(Cursor::new(input), &mut output)
        .expect("run_on succeeds");
    String::from_utf8(output)
        .expect("utf8 wire")
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid frame"))
        .collect()
}

#[test]
fn registration_phase_emits_in_order() {
    let frames = converse(greeter(), &[HELLO_ACK, r#"{"type":"shutdown"}"#]);
    let types: Vec<&str> = frames.iter().map(|f| f["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        vec![
            "hello",
            "register_tool",
            "register_context",
            "subscribe",
            "ready",
            "shutdown_ack"
        ]
    );

    let hello = &frames[0];
    assert_eq!(hello["name"], "greet");
    assert_eq!(hello["version"], "1.0.0");
    assert_eq!(hello["capabilities"][0], "tools");
    assert_eq!(hello["min_protocol"], 2);

    let tool = &frames[1];
    assert_eq!(tool["name"], "greet");
    assert_eq!(tool["schema"]["type"], "object");
    assert_eq!(tool["read_only"], true);
    assert_eq!(tool["authority"], "local-read");
    assert_eq!(tool["essential"], true);

    assert_eq!(frames[2]["text"], "Prefer `greet`.");
    assert_eq!(frames[3]["events"][0], "session_start");
}

#[test]
fn tool_calls_dispatch_and_answer() {
    let frames = converse(
        greeter(),
        &[
            HELLO_ACK,
            r#"{"type":"tool_call","id":"t1","name":"greet","args":{"name":"drew"}}"#,
            r#"{"type":"shutdown"}"#,
        ],
    );
    let result = frames
        .iter()
        .find(|f| f["type"] == "tool_result")
        .expect("a tool_result");
    assert_eq!(result["id"], "t1");
    assert_eq!(result["content"][0]["text"], "hello, drew (from /work)");
    assert_eq!(result["is_error"], serde_json::Value::Null, "not an error");
}

#[test]
fn session_start_refreshes_the_cwd() {
    let frames = converse(
        greeter(),
        &[
            HELLO_ACK,
            r#"{"type":"event","event":"session_start","cwd":"/elsewhere"}"#,
            r#"{"type":"tool_call","id":"t2","name":"greet","args":{}}"#,
            r#"{"type":"shutdown"}"#,
        ],
    );
    let result = frames
        .iter()
        .find(|f| f["type"] == "tool_result")
        .expect("a tool_result");
    assert_eq!(
        result["content"][0]["text"], "hello, world (from /elsewhere)",
        "the handler must see the moved cwd"
    );
}

#[test]
fn unknown_tools_and_malformed_calls_answer_errors() {
    let frames = converse(
        greeter(),
        &[
            HELLO_ACK,
            r#"{"type":"tool_call","id":"t3","name":"nope","args":{}}"#,
            r#"{"type":"tool_call","id":"t4","name":5}"#,
            r#"{"type":"shutdown"}"#,
        ],
    );
    let results: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .collect();
    assert_eq!(results.len(), 2, "both ids must be answered");
    assert_eq!(results[0]["id"], "t3");
    assert_eq!(results[0]["is_error"], true);
    assert!(results[0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("unknown tool"));
    assert_eq!(results[1]["id"], "t4");
    assert_eq!(results[1]["is_error"], true, "malformed calls answer too");
}

#[test]
fn panicking_handlers_answer_an_error_and_the_loop_survives() {
    let ext = Extension::new("flaky", "0.1.0").tool(
        Tool::new("boom", "Explodes on demand", r#"{"type":"object"}"#),
        |call, _host| {
            if call.arg_bool("explode").unwrap_or(false) {
                panic!("kaboom");
            }
            ToolResult::text("fine")
        },
    );
    let frames = converse(
        ext,
        &[
            HELLO_ACK,
            r#"{"type":"tool_call","id":"b1","name":"boom","args":{"explode":true}}"#,
            r#"{"type":"tool_call","id":"b2","name":"boom","args":{}}"#,
            r#"{"type":"shutdown"}"#,
        ],
    );
    let results: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] == "tool_result")
        .collect();
    assert_eq!(results[0]["id"], "b1");
    assert_eq!(results[0]["is_error"], true);
    assert_eq!(results[1]["id"], "b2");
    assert_eq!(
        results[1]["content"][0]["text"], "fine",
        "loop survives the panic"
    );
}

#[test]
fn a_multiline_schema_fails_startup() {
    // The schema is passed through as raw bytes, so a pretty-printed one
    // would embed literal newlines inside an LF-delimited frame.
    let ext = Extension::new("pretty", "0.1.0").tool(
        Tool::new("x", "d", "{\n  \"type\": \"object\"\n}"),
        |_call, _host| ToolResult::text("unreachable"),
    );
    let mut output = Vec::new();
    let err = ext
        .run_on(Cursor::new(String::new()), &mut output)
        .expect_err("a multi-line schema must fail startup");
    assert!(err.to_string().contains("single line"), "got: {err}");
}

#[test]
fn a_low_host_protocol_fails_the_run() {
    let ack = r#"{"type":"hello_ack","protocol_version":1,"zot_version":"0.9","provider":"p","model":"m","cwd":"/w"}"#;
    let input = format!("{ack}\n");
    let mut output = Vec::new();
    let err = greeter()
        .run_on(Cursor::new(input), &mut output)
        .expect_err("protocol 1 host must be refused");
    assert!(err.to_string().contains("requires 2"), "got: {err}");
}

#[test]
fn eof_is_a_clean_exit_and_unknown_frames_are_skipped() {
    // No shutdown frame: stdin just ends after an unknown frame type.
    let frames = converse(greeter(), &[HELLO_ACK, r#"{"type":"future_thing"}"#]);
    assert_eq!(
        frames.last().unwrap()["type"],
        "ready",
        "nothing after registration; unknown frame skipped, EOF exits clean"
    );
}
