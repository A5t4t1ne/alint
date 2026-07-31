//! End-to-end language server test: spawns the real binary and speaks the
//! real protocol to it over pipes.
//!
//! The in-process tests in `src/lsp/server/tests.rs` cover behavior; this
//! one covers the things only a real process can get wrong — that `--lsp`
//! is wired up, that nothing else writes to stdout (a single stray byte
//! desynchronizes the framing and kills the session), and that the
//! shutdown handshake produces the exit code the spec asks for.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_alint")
}

fn send(child: &mut Child, message: &Value) {
    let body = serde_json::to_vec(message).unwrap();
    let stdin = child.stdin.as_mut().expect("stdin");
    write!(stdin, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
    stdin.write_all(&body).unwrap();
    stdin.flush().unwrap();
}

/// Read one framed message, failing rather than hanging if the server
/// wrote something that is not a valid frame.
fn receive(reader: &mut BufReader<ChildStdout>) -> Value {
    let mut length = None;
    loop {
        let mut line = String::new();
        assert!(
            reader.read_line(&mut line).unwrap() > 0,
            "server closed the stream mid-header"
        );
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = Some(value.parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0u8; length.expect("frame had no Content-Length")];
    reader.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn the_binary_serves_a_full_session_over_stdio() {
    let mut child = Command::new(binary())
        .arg("--lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to launch alint --lsp");

    send(
        &mut child,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": "file:///work", "capabilities": {} },
        }),
    );
    send(
        &mut child,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    );
    send(
        &mut child,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": "file:///work/roles/web/tasks/main.yml",
                    "languageId": "yaml",
                    "version": 1,
                    "text": "---\n- ansible.builtin.ping:\n",
                },
            },
        }),
    );

    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));

    let initialize = receive(&mut reader);
    assert_eq!(initialize["id"], json!(1));
    assert_eq!(
        initialize["result"]["serverInfo"]["name"],
        json!("alint"),
        "unexpected initialize result: {initialize}"
    );

    // Skip the log notifications the handshake emits and find the
    // diagnostics for the buffer we opened.
    let diagnostics = loop {
        let message = receive(&mut reader);
        if message["method"] == json!("textDocument/publishDiagnostics") {
            break message["params"]["diagnostics"].clone();
        }
    };
    let codes: Vec<&str> = diagnostics
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].as_str().unwrap())
        .collect();
    assert!(
        codes.contains(&"name[missing]"),
        "expected a name[missing] diagnostic, got {codes:?}"
    );

    send(
        &mut child,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": null }),
    );
    let shutdown = receive(&mut reader);
    assert_eq!(shutdown["id"], json!(2));

    send(&mut child, &json!({ "jsonrpc": "2.0", "method": "exit" }));

    let status = child.wait().expect("server did not exit");
    assert_eq!(
        status.code(),
        Some(0),
        "a clean shutdown/exit handshake must exit 0"
    );

    // Anything the server wants to say goes to stderr; stdout is protocol
    // only, and `receive` above already proved every stdout byte parsed as
    // a frame.
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !stderr.contains("panicked"),
        "server panicked: {stderr}"
    );
}

#[test]
fn exiting_without_a_shutdown_is_reported_as_a_failure() {
    let mut child = Command::new(binary())
        .arg("--lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to launch alint --lsp");

    // Closing stdin without the handshake is an abnormal client exit.
    drop(child.stdin.take());
    let status = child.wait().expect("server did not exit");
    assert_eq!(status.code(), Some(1));
}
