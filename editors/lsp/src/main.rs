use lsp_server::{Connection, Message, Notification, Response};
use rsluau::{
    ast::Item,
    compile_source,
    diagnostic::{Diagnostics, Level},
    lexer::Lexer,
    optimize::OptLevel,
    parser::Parser,
    span::Span,
    token::{Token, TokenKind},
    CompileOptions,
};
use serde_json::{json, Value};
use std::{collections::HashMap, error::Error};
use url::Url;

struct Symbol {
    name: String,
    kind: u8,
    completion: u8,
    span: Span,
    selection: Span,
    signature: String,
}

struct Document {
    text: String,
    lines: Vec<usize>,
    tokens: Vec<Token>,
    symbols: Vec<Symbol>,
}

impl Document {
    fn new(text: String) -> Self {
        let mut lines = vec![0];
        lines.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        let mut errors = Diagnostics::new();
        let tokens = Lexer::new(0, &text).tokenize(&mut errors);
        let program = Parser::new(tokens.clone(), &mut errors).parse_program();
        let mut symbols = Vec::new();
        for item in program.items {
            let (name, span, kind, completion) = match item {
                Item::Fn(x) => (x.name, x.span, 12, 3),
                Item::Struct(x) => (x.name, x.span, 23, 22),
                Item::Enum(x) => (x.name, x.span, 10, 13),
                Item::Trait(x) => (x.name, x.span, 11, 8),
                Item::Const(x) => (x.name, x.span, 14, 21),
                Item::TypeAlias(x) => (x.name, x.span, 26, 25),
                Item::Mod(x) => (x.name, x.span, 2, 9),
                _ => continue,
            };
            let start = tokens.partition_point(|t| t.span.start < span.start);
            let mut region = tokens[start..]
                .iter()
                .take_while(|t| t.span.start < span.end);
            let Some(selection) = region
                .find(|t| matches!(&t.kind,TokenKind::Ident(n) if n == &name))
                .map(|t| t.span)
            else {
                continue;
            };
            let end = region
                .find(|t| matches!(t.kind, TokenKind::LBrace | TokenKind::Semi))
                .map_or(span.end, |t| t.span.start);
            let signature = text.get(span.start..end).unwrap_or(&name).trim().to_owned();
            symbols.push(Symbol {
                name,
                span,
                selection,
                kind,
                completion,
                signature,
            });
        }
        Self {
            text,
            lines,
            tokens,
            symbols,
        }
    }

    fn position(&self, byte: usize) -> Value {
        let mut byte = byte.min(self.text.len());
        while !self.text.is_char_boundary(byte) {
            byte -= 1;
        }
        let line = self.lines.partition_point(|&i| i <= byte) - 1;
        let column = self.text[self.lines[line]..byte]
            .trim_end_matches('\r')
            .encode_utf16()
            .count();
        json!({"line":line,"character":column})
    }

    fn range(&self, span: Span) -> Value {
        json!({"start":self.position(span.start),"end":self.position(span.end)})
    }

    fn lookup(&self, pos: &Value) -> Option<(&Symbol, Span)> {
        let line = pos["line"].as_u64()? as usize;
        let column = pos["character"].as_u64()? as usize;
        let start = *self.lines.get(line)?;
        let text = self.text[start..].split('\n').next()?;
        let mut units = 0;
        let (offset, _) = text.char_indices().find(|(_, c)| {
            units += c.len_utf16();
            units > column
        })?;
        let byte = start + offset;
        let i = self.tokens.partition_point(|t| t.span.end <= byte);
        let token = self.tokens.get(i)?;
        if byte < token.span.start
            || i > 0
                && matches!(
                    self.tokens[i - 1].kind,
                    TokenKind::Dot | TokenKind::ColonColon
                )
        {
            return None;
        }
        let TokenKind::Ident(name) = &token.kind else {
            return None;
        };
        self.symbols
            .iter()
            .find(|s| s.name == *name)
            .map(|s| (s, token.span))
    }

    fn diagnostics(&self, uri: &str) -> Vec<Value> {
        let path = Url::parse(uri).ok().and_then(|u| u.to_file_path().ok());
        let opts = CompileOptions {
            opt_level: OptLevel::O0,
            ..Default::default()
        };
        let result = compile_source(
            uri,
            &self.text,
            path.as_deref().and_then(|p| p.parent()),
            &opts,
        );
        result.diagnostics.items.into_iter().map(|d|{
            let span = d.labels.iter().find(|l|l.primary).map(|l|l.span).unwrap_or_default();
            let mut message = d.message;
            for help in d.help {message.push('\n');message.push_str(&help);}
            let range = if span.file_id == 0 { self.range(span) } else {
                if let Some(file) = result.sources.get(span.file_id) {
                    let (line,col) = file.line_col(span.start);
                    message = format!("{}:{line}:{col} {message}",file.name);
                }
                self.range(Span::dummy())
            };
            let severity = if d.level == Level::Error {1} else {2};
            json!({"source":"rsluau","severity":severity,"code":d.code,"message":message,"range":range})
        }).collect()
    }

    fn query(&self, method: &str, uri: &str, pos: &Value) -> Option<Value> {
        let result = match method {
            "textDocument/documentSymbol" => Value::Array(self.symbols.iter().map(|s|json!({
                "name":s.name,"kind":s.kind,"range":self.range(s.span),"selectionRange":self.range(s.selection)
            })).collect()),
            "textDocument/completion" => Value::Array(self.symbols.iter().map(|s|json!({
                "label":s.name,"kind":s.completion,"detail":s.signature
            })).collect()),
            "textDocument/hover" => self.lookup(pos).map(|(s,span)|json!({
                "contents":{"kind":"plaintext","value":s.signature},"range":self.range(span)
            })).unwrap_or(Value::Null),
            "textDocument/definition" => self.lookup(pos).map(|(s,_)|json!({
                "uri":uri,"range":self.range(s.selection)
            })).unwrap_or(Value::Null),
            _ => return None,
        };
        Some(result)
    }
}

fn run(connection: &Connection) -> Result<(), Box<dyn Error>> {
    connection.initialize(json!({
        "positionEncoding":"utf-16",
        "textDocumentSync":{"openClose":true,"change":1},
        "hoverProvider":true,
        "definitionProvider":true,
        "documentSymbolProvider":true,
        "completionProvider":{}
    }))?;
    let mut docs = HashMap::<String, Document>::new();
    for message in &connection.receiver {
        match message {
            Message::Notification(n) => {
                if n.method == "exit" {
                    break;
                }
                let td = &n.params["textDocument"];
                let Some(uri) = td["uri"].as_str() else {
                    continue;
                };
                let text = match n.method.as_str() {
                    "textDocument/didOpen" => td["text"].as_str(),
                    "textDocument/didChange" => n.params["contentChanges"]
                        .as_array()
                        .and_then(|a| a.last())
                        .filter(|c| c.get("range").is_none())
                        .and_then(|c| c["text"].as_str()),
                    "textDocument/didClose" => None,
                    _ => continue,
                };
                let mut params = json!({"uri":uri,"diagnostics":[]});
                if let Some(text) = text {
                    let checked = std::panic::catch_unwind(|| {
                        let doc = Document::new(text.to_owned());
                        let diagnostics = doc.diagnostics(uri);
                        (doc, diagnostics)
                    });
                    match checked {
                        Ok((doc, diags)) => {
                            docs.insert(uri.to_owned(), doc);
                            params["diagnostics"] = Value::Array(diags);
                        }
                        Err(_) => {
                            docs.remove(uri);
                            let origin = json!({"line":0,"character":0});
                            params["diagnostics"] = json!([{"message":"Compiler could not analyze this document","severity":1,"range":{"start":origin,"end":origin}}]);
                        }
                    }
                    if td["version"].is_number() {
                        params["version"] = td["version"].clone();
                    }
                } else if n.method == "textDocument/didClose" {
                    docs.remove(uri);
                } else {
                    continue;
                }
                connection.sender.send(
                    Notification::new("textDocument/publishDiagnostics".into(), params).into(),
                )?;
            }
            Message::Request(req) => {
                if connection.handle_shutdown(&req)? {
                    break;
                }
                let uri = req.params["textDocument"]["uri"]
                    .as_str()
                    .unwrap_or_default();
                let response = if let Some(doc) = docs.get(uri) {
                    match doc.query(&req.method, uri, &req.params["position"]) {
                        Some(result) => Response::new_ok(req.id, result),
                        None => Response::new_err(req.id, -32601, "Unsupported method".into()),
                    }
                } else {
                    Response::new_err(req.id, -32602, "Document is not open".into())
                };
                connection.sender.send(response.into())?;
            }
            Message::Response(_) => {}
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let (connection, threads) = Connection::stdio();
    run(&connection)?;
    drop(connection);
    threads.join()?;
    Ok(())
}
