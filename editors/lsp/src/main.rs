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
    version: i64,
    text: String,
    lines: Vec<usize>,
    tokens: Vec<Token>,
    symbols: Vec<Symbol>,
}

impl Document {
    fn line_starts(text: &str) -> Vec<usize> {
        let mut lines = vec![0];
        let bytes = text.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
                lines.push(i + 1);
            }
        }
        lines
    }

    fn byte_at(text: &str, lines: &[usize], pos: &Value) -> Option<usize> {
        let line = usize::try_from(pos["line"].as_u64()?).ok()?;
        let mut units = usize::try_from(pos["character"].as_u64()?).ok()?;
        let start = *lines.get(line)?;
        let end = lines.get(line + 1).copied().unwrap_or(text.len());
        let content = text[start..end].trim_end_matches(['\r', '\n']);
        for (i, ch) in content.char_indices() {
            if units == 0 {
                return Some(start + i);
            }
            units = units.checked_sub(ch.len_utf16())?;
        }
        Some(start + content.len())
    }

    fn apply_changes(&self, changes: &[Value]) -> Option<String> {
        if changes.is_empty() {
            return None;
        }
        let mut text = self.text.clone();
        for (i, change) in changes.iter().enumerate() {
            let replacement = change["text"].as_str()?;
            if let Some(range) = change.get("range") {
                let updated_lines;
                let lines = if i == 0 {
                    &self.lines
                } else {
                    updated_lines = Self::line_starts(&text);
                    &updated_lines
                };
                let start = Self::byte_at(&text, lines, &range["start"])?;
                let end = Self::byte_at(&text, lines, &range["end"])?;
                if start > end {
                    return None;
                }
                text.replace_range(start..end, replacement);
            } else {
                text.clear();
                text.push_str(replacement);
            }
        }
        Some(text)
    }

    fn new(text: String, version: i64) -> Self {
        Self {
            version,
            lines: Self::line_starts(&text),
            text,
            tokens: Vec::new(),
            symbols: Vec::new(),
        }
    }

    fn index(&self) -> (Vec<Token>, Vec<Symbol>) {
        let text = &self.text;
        let mut errors = Diagnostics::new();
        let tokens = Lexer::new(0, text).tokenize(&mut errors);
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
        (tokens, symbols)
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
        let byte = Self::byte_at(&self.text, &self.lines, pos)?;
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

    fn references(&self, uri: &str, pos: &Value, include_declaration: bool) -> Option<Value> {
        let (symbol, _) = self.lookup(pos)?;
        if symbol.kind != 12 {
            return None;
        }
        let mut locations = Vec::new();
        for (i, token) in self.tokens.iter().enumerate() {
            if !matches!(&token.kind, TokenKind::Ident(name) if name == &symbol.name) {
                continue;
            }
            let prev = i.checked_sub(1).map(|j| &self.tokens[j].kind);
            if matches!(prev, Some(TokenKind::Dot | TokenKind::ColonColon)) {
                continue;
            }
            if token.span == symbol.selection {
                if !include_declaration {
                    continue;
                }
            } else if matches!(prev, Some(TokenKind::Fn))
                || !matches!(
                    self.tokens.get(i + 1).map(|t| &t.kind),
                    Some(TokenKind::LParen)
                )
            {
                return None;
            }
            locations.push(json!({"uri":uri, "range":self.range(token.span)}));
        }
        Some(Value::Array(locations))
    }

    fn query(&self, method: &str, uri: &str, params: &Value) -> Option<Value> {
        let pos = &params["position"];
        let result = match method {
            "textDocument/references" => {
                let include = params["context"]["includeDeclaration"].as_bool().unwrap_or(false);
                self.references(uri, pos, include).unwrap_or(Value::Null)
            }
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
        "textDocumentSync":{"openClose":true,"change":2},
        "hoverProvider":true,
        "definitionProvider":true,
        "referencesProvider":true,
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
                let mut params = json!({"uri":uri,"diagnostics":[]});
                if n.method == "textDocument/didClose" {
                    docs.remove(uri);
                } else {
                    let Some(version) = td["version"].as_i64() else {
                        continue;
                    };
                    let text = match n.method.as_str() {
                        "textDocument/didOpen" if !docs.contains_key(uri) => {
                            td["text"].as_str().map(str::to_owned)
                        }
                        "textDocument/didChange" => docs
                            .get(uri)
                            .filter(|doc| version > doc.version)
                            .and_then(|doc| {
                                doc.apply_changes(n.params["contentChanges"].as_array()?)
                            }),
                        _ => None,
                    };
                    let Some(text) = text else { continue };
                    let mut doc = Document::new(text, version);
                    let checked = std::panic::catch_unwind(|| (doc.index(), doc.diagnostics(uri)));
                    match checked {
                        Ok((index, diags)) => {
                            (doc.tokens, doc.symbols) = index;
                            params["diagnostics"] = Value::Array(diags);
                        }
                        Err(_) => {
                            let origin = json!({"line":0,"character":0});
                            params["diagnostics"] = json!([{"message":"Compiler could not analyze this document","severity":1,"range":{"start":origin,"end":origin}}]);
                        }
                    }
                    docs.insert(uri.to_owned(), doc);
                    params["version"] = json!(version);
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
                    match doc.query(&req.method, uri, &req.params) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_edits_across_line_endings() {
        let doc = Document::new("🐾a\r\nbế\nc\rd".into(), 1);
        let edits = [
            json!({"range":{"start":{"line":0,"character":2},"end":{"line":1,"character":1}},"text":"!"}),
            json!({"range":{"start":{"line":1,"character":1},"end":{"line":2,"character":0}},"text":"\r\n"}),
        ];
        assert_eq!(doc.apply_changes(&edits).unwrap(), "🐾!ế\nc\r\nd");
        assert_eq!(doc.position("🐾a\r".len()), json!({"line":0,"character":3}));
        assert_eq!(
            doc.position("🐾a\r\n".len()),
            json!({"line":1,"character":0})
        );
        assert_eq!(doc.apply_changes(&[json!({"range":{"start":{"line":2,"character":0},"end":{"line":1,"character":0}},"text":"bad"})]),None);
    }
}
