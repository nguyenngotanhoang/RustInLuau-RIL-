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
    let init = read();
    let capabilities = &init["result"]["capabilities"];
    assert_eq!(capabilities["positionEncoding"], "utf-16");
    assert_eq!(capabilities["textDocumentSync"]["change"], 2);
    assert_eq!(capabilities["referencesProvider"], true);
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
    for (id, include, count) in [(7, false, 1), (8, true, 2)] {
        let mut request = params.clone();
        request["context"] = json!({"includeDeclaration":include});
        send(Some(id), "textDocument/references", request);
        let reply = read();
        let locations = reply["result"].as_array().unwrap();
        assert_eq!(locations.len(), count);
        assert_eq!(
            locations.last().unwrap()["range"]["start"],
            params["position"]
        );
    }
    let change = |version: i32, edits: Value| {
        json!({
            "textDocument":{"uri":uri,"version":version},
            "contentChanges":edits
        })
    };
    let edit = |line: usize, from: usize, to: usize, text: &str| {
        json!({
            "range":{"start":{"line":line,"character":from},"end":{"line":line,"character":to}},"text":text
        })
    };
    send(
        None,
        "textDocument/didChange",
        change(
            3,
            json!([
                edit(0, 0, 0, "\r\n"),
                edit(2, column, column + 5, "missing"),
                edit(1, 3, 8, "missing")
            ]),
        ),
    );
    let msg = read();
    assert_eq!(msg["params"]["version"], 3);
    assert_eq!(msg["params"]["diagnostics"], json!([]));
    for stale in [2, 3] {
        send(
            None,
            "textDocument/didChange",
            change(stale, json!([{"text":"fn old() {}"}])),
        );
    }
    let middle_of_emoji = text
        .lines()
        .nth(1)
        .unwrap()
        .split('🐾')
        .next()
        .unwrap()
        .encode_utf16()
        .count()
        + 1;
    send(
        None,
        "textDocument/didChange",
        change(
            4,
            json!([
                edit(1, 3, 10, "bad"),
                edit(2, middle_of_emoji, middle_of_emoji, "!")
            ]),
        ),
    );
    send(Some(9), "textDocument/documentSymbol", params.clone());
    let reply = read();
    assert_eq!(reply["id"], 9);
    assert_eq!(reply["result"][0]["name"], "missing");
    send(
        None,
        "textDocument/didChange",
        change(
            5,
            json!([
                {"text":"fn f() {}\r\nfn main() { let f = 2; }"},
                edit(1, 20, 21, "3")
            ]),
        ),
    );
    let current = read();
    assert_eq!(current["params"]["version"], 5);
    assert_eq!(current["params"]["diagnostics"], json!([]));
    send(
        Some(10),
        "textDocument/references",
        json!({"textDocument":{"uri":uri},"position":{"line":0,"character":3}}),
    );
    assert_eq!(read()["result"], Value::Null);
    send(None, "textDocument/didClose", params);
    assert_eq!(read()["params"]["diagnostics"], json!([]));
    send(Some(6), "shutdown", Value::Null);
    assert_eq!(read()["id"], 6);
    send(None, "exit", Value::Null);
    drop(input);
    assert!(child.wait().unwrap().success());
}
