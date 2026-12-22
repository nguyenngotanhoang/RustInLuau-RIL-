use lsp_server::Message;
use serde_json::{json, Value};
use std::io::{BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn lifecycle_and_utf16_navigation() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rsluau-lsp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut send = |id: Option<i32>, method: &str, params: Value| {
        let mut message = json!({"jsonrpc":"2.0","method":method,"params":params});
        if let Some(id) = id {
            message["id"] = json!(id);
        }
        let body = message.to_string();
        write!(input, "Content-Length: {}\r\n\r\n{}", body.len(), body).unwrap();
        input.flush().unwrap();
    };
    let mut read = || -> Value {
        let message = Message::read(&mut output).unwrap().unwrap();
        serde_json::to_value(message).unwrap()
    };
    send(Some(1), "initialize", json!({"capabilities":{}}));
    assert_eq!(
        read()["result"]["capabilities"]["positionEncoding"],
        "utf-16"
    );
    send(None, "initialized", json!({}));
    let uri = "file:///tmp/hello%20world.rsluau";
    let broken = "fn main() { println!(\"🐾\"); missing(); }";
    send(
        None,
        "textDocument/didOpen",
        json!({"textDocument":{"uri":uri,"version":1,"languageId":"rsluau","text":broken}}),
    );
    let msg = read();
    assert_eq!(msg["method"], "textDocument/publishDiagnostics");
    let error = &msg["params"]["diagnostics"][0];
    assert_eq!(error["code"], "E0004");
    assert_eq!(
        error["range"]["start"]["character"],
        broken
            .split("missing")
            .next()
            .unwrap()
            .encode_utf16()
            .count()
    );
    let text = "fn greet() {}\r\nfn main() { println!(\"🐾\"); greet(); }";
    send(
        None,
        "textDocument/didChange",
        json!({"textDocument":{"uri":uri,"version":2},"contentChanges":[{"text":text}]}),
    );
    let msg = read();
    assert_eq!(msg["params"]["version"], 2);
    assert_eq!(msg["params"]["diagnostics"], json!([]));
    let column = text
        .lines()
        .nth(1)
        .unwrap()
        .split("greet")
        .next()
        .unwrap()
        .encode_utf16()
        .count();
    let params = json!({"textDocument":{"uri":uri},"position":{"line":1,"character":column}});
    send(Some(2), "textDocument/definition", params.clone());
    assert_eq!(
        read()["result"]["range"]["start"],
        json!({"line":0,"character":3})
    );
    send(Some(3), "textDocument/hover", params.clone());
    assert_eq!(read()["result"]["contents"]["value"], "fn greet()");
    send(Some(4), "textDocument/documentSymbol", params.clone());
    assert_eq!(read()["result"][1]["name"], "main");
    send(Some(5), "textDocument/completion", params.clone());
    assert_eq!(read()["result"][0]["label"], "greet");
    send(None, "textDocument/didClose", params);
    assert_eq!(read()["params"]["diagnostics"], json!([]));
    send(Some(6), "shutdown", Value::Null);
    assert_eq!(read()["id"], 6);
    send(None, "exit", Value::Null);
    drop(input);
    assert!(child.wait().unwrap().success());
}
