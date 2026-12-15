use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::span::Span;
use crate::token::{Token, TokenKind};

pub struct Lexer<'a> {
    file_id: usize,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(file_id: usize, src: &'a str) -> Self {
        Self {
            file_id,
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    pub fn tokenize(mut self, diags: &mut Diagnostics) -> Vec<Token> {
        let mut tokens = Vec::new();
        loop {
            self.skip_whitespace_and_comments(diags);
            let start = self.pos;
            if self.pos >= self.bytes.len() {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span: Span::new(self.file_id, start, start),
                });
                break;
            }

            let b = self.bytes[self.pos];

            // Raw string: r"..." or r#"..."#
            if b == b'r' && self.is_raw_string_start() {
                if let Some(s) = self.lex_raw_string(diags) {
                    tokens.push(Token {
                        kind: TokenKind::Str(s),
                        span: Span::new(self.file_id, start, self.pos),
                    });
                }
                continue;
            }

            // Identifier / keyword
            if is_ident_start(b) {
                let ident = self.lex_ident();
                let kind = keyword_or_ident(ident);
                tokens.push(Token {
                    kind,
                    span: Span::new(self.file_id, start, self.pos),
                });
                continue;
            }

            // Number literal
            if b.is_ascii_digit() {
                let kind = self.lex_number(diags);
                tokens.push(Token {
                    kind,
                    span: Span::new(self.file_id, start, self.pos),
                });
                continue;
            }

            // String literal
            if b == b'"' {
                let s = self.lex_string(diags);
                tokens.push(Token {
                    kind: TokenKind::Str(s),
                    span: Span::new(self.file_id, start, self.pos),
                });
                continue;
            }

            // Char literal or lifetime/label ('a vs 'outer)
            if b == b'\'' {
                let kind = self.lex_char_or_label(diags);
                tokens.push(Token {
                    kind,
                    span: Span::new(self.file_id, start, self.pos),
                });
                continue;
            }

            // Operators and punctuation
            if let Some(kind) = self.lex_punct() {
                tokens.push(Token {
                    kind,
                    span: Span::new(self.file_id, start, self.pos),
                });
                continue;
            }

            // Unknown character
            let ch = self.src[self.pos..].chars().next().unwrap_or('\0');
            self.pos += ch.len_utf8();
            diags.push(
                Diagnostic::error(
                    "E0001",
                    format!("unexpected character `{}`", ch),
                    Span::new(self.file_id, start, self.pos),
                )
                .with_label("unrecognized token"),
            );
        }
        tokens
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_whitespace_and_comments(&mut self, diags: &mut Diagnostics) {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'/') {
                self.pos += 2;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                let start = self.pos;
                self.pos += 2;
                let mut depth = 1usize;
                while depth > 0 && self.pos < self.bytes.len() {
                    if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                        depth += 1;
                        self.pos += 2;
                    } else if self.peek() == Some(b'*') && self.peek_at(1) == Some(b'/') {
                        depth -= 1;
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                    }
                }
                if depth > 0 {
                    diags.push(Diagnostic::error(
                        "E0001",
                        "unterminated block comment",
                        Span::new(self.file_id, start, self.pos),
                    ));
                }
                continue;
            }
            break;
        }
    }

    fn is_raw_string_start(&self) -> bool {
        let mut i = self.pos + 1;
        while i < self.bytes.len() && self.bytes[i] == b'#' {
            i += 1;
        }
        i < self.bytes.len() && self.bytes[i] == b'"'
    }

    fn lex_raw_string(&mut self, diags: &mut Diagnostics) -> Option<String> {
        let start = self.pos;
        self.pos += 1; // skip 'r'
        let mut hashes = 0usize;
        while self.peek() == Some(b'#') {
            hashes += 1;
            self.pos += 1;
        }
        self.pos += 1; // skip '"'
        let content_start = self.pos;
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'"' {
                let mut h = 0usize;
                while h < hashes && self.peek_at(1 + h) == Some(b'#') {
                    h += 1;
                }
                if h == hashes {
                    let s = self.src[content_start..self.pos].to_string();
                    self.pos += 1 + hashes;
                    return Some(s);
                }
            }
            self.pos += 1;
        }
        diags.push(Diagnostic::error(
            "E0001",
            "unterminated raw string literal",
            Span::new(self.file_id, start, self.pos),
        ));
        None
    }

    fn lex_ident(&mut self) -> &'a str {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if is_ident_continue(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
        &self.src[start..self.pos]
    }

    fn lex_number(&mut self, diags: &mut Diagnostics) -> TokenKind {
        let start = self.pos;

        // Hex / Bin / Octal
        if self.peek() == Some(b'0') {
            if let Some(prefix) = self.peek_at(1) {
                let radix = match prefix {
                    b'x' | b'X' => Some(16),
                    b'b' | b'B' => Some(2),
                    b'o' | b'O' => Some(8),
                    _ => None,
                };
                if let Some(radix) = radix {
                    self.pos += 2;
                    let mut digits = String::new();
                    while let Some(b) = self.peek() {
                        if b == b'_' {
                            self.pos += 1;
                            continue;
                        }
                        if (b as char).is_digit(radix) {
                            digits.push(b as char);
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    let suffix = self.lex_num_suffix();
                    match i64::from_str_radix(&digits, radix) {
                        Ok(v) => return TokenKind::Int(v, suffix),
                        Err(_) => {
                            diags.push(Diagnostic::error(
                                "E0001",
                                "invalid integer literal",
                                Span::new(self.file_id, start, self.pos),
                            ));
                            return TokenKind::Int(0, suffix);
                        }
                    }
                }
            }
        }

        let mut text = String::new();
        let mut is_float = false;

        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                text.push(b as char);
                self.pos += 1;
            } else if b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }

        // Fractional part: only if '.' followed by a digit (not '..' or '.method()')
        if self.peek() == Some(b'.') && self.peek_at(1).map_or(false, |c| c.is_ascii_digit()) {
            is_float = true;
            text.push('.');
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    text.push(b as char);
                    self.pos += 1;
                } else if b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        // Exponent
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            text.push('e');
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                text.push(self.advance().unwrap() as char);
            }
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    text.push(b as char);
                    self.pos += 1;
                } else if b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        let suffix = self.lex_num_suffix();
        if matches!(suffix.as_deref(), Some("f32" | "f64")) {
            is_float = true;
        }

        if is_float {
            match text.parse::<f64>() {
                Ok(v) => TokenKind::Float(v, suffix),
                Err(_) => {
                    diags.push(Diagnostic::error(
                        "E0001",
                        "invalid float literal",
                        Span::new(self.file_id, start, self.pos),
                    ));
                    TokenKind::Float(0.0, suffix)
                }
            }
        } else {
            match text.parse::<i64>() {
                Ok(v) => TokenKind::Int(v, suffix),
                Err(_) => {
                    diags.push(Diagnostic::error(
                        "E0001",
                        "integer literal out of range",
                        Span::new(self.file_id, start, self.pos),
                    ));
                    TokenKind::Int(0, suffix)
                }
            }
        }
    }

    fn lex_num_suffix(&mut self) -> Option<String> {
        if let Some(b) = self.peek() {
            if is_ident_start(b) {
                return Some(self.lex_ident().to_string());
            }
        }
        None
    }

    fn lex_string(&mut self, diags: &mut Diagnostics) -> String {
        let start = self.pos;
        self.pos += 1; // opening '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return out;
            }
            if b == b'\\' {
                self.pos += 1;
                if let Some(esc) = self.advance() {
                    match esc {
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'\\' => out.push('\\'),
                        b'"' => out.push('"'),
                        b'\'' => out.push('\''),
                        b'0' => out.push('\0'),
                        other => {
                            out.push('\\');
                            out.push(other as char);
                        }
                    }
                }
                continue;
            }
            let ch = self.src[self.pos..].chars().next().unwrap();
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        diags.push(Diagnostic::error(
            "E0001",
            "unterminated string literal",
            Span::new(self.file_id, start, self.pos),
        ));
        out
    }

    fn lex_char_or_label(&mut self, diags: &mut Diagnostics) -> TokenKind {
        let start = self.pos;
        self.pos += 1; // skip '\''

        // Check escaped char literal: '\n', '\\', etc.
        if self.peek() == Some(b'\\') {
            self.pos += 1;
            let ch = match self.advance() {
                Some(b'n') => '\n',
                Some(b'r') => '\r',
                Some(b't') => '\t',
                Some(b'\\') => '\\',
                Some(b'\'') => '\'',
                Some(b'"') => '"',
                Some(b'0') => '\0',
                Some(c) => c as char,
                None => '\0',
            };
            if self.peek() == Some(b'\'') {
                self.pos += 1;
            } else {
                diags.push(Diagnostic::error(
                    "E0001",
                    "unterminated character literal",
                    Span::new(self.file_id, start, self.pos),
                ));
            }
            return TokenKind::Char(ch);
        }

        // Peek ahead: if single char followed by `'`, it's a Char literal; otherwise Lifetime/Label
        if let Some(ch) = self.src[self.pos..].chars().next() {
            let next_pos = self.pos + ch.len_utf8();
            if self.bytes.get(next_pos) == Some(&b'\'') {
                self.pos = next_pos + 1;
                return TokenKind::Char(ch);
            }
        }

        // Lifetime / loop label `'outer`
        if self.peek().map_or(false, is_ident_start) {
            let name = self.lex_ident().to_string();
            return TokenKind::Lifetime(name);
        }

        diags.push(Diagnostic::error(
            "E0001",
            "invalid character literal or label",
            Span::new(self.file_id, start, self.pos),
        ));
        TokenKind::Char('\0')
    }

    fn lex_punct(&mut self) -> Option<TokenKind> {
        let b0 = self.peek()?;
        let b1 = self.peek_at(1);
        let b2 = self.peek_at(2);

        // 3-char tokens
        match (b0, b1, b2) {
            (b'.', Some(b'.'), Some(b'=')) => {
                self.pos += 3;
                return Some(TokenKind::DotDotEq);
            }
            (b'<', Some(b'<'), Some(b'=')) => {
                self.pos += 3;
                return Some(TokenKind::ShlEq);
            }
            (b'>', Some(b'>'), Some(b'=')) => {
                self.pos += 3;
                return Some(TokenKind::ShrEq);
            }
            _ => {}
        }

        // 2-char tokens
        match (b0, b1) {
            (b':', Some(b':')) => {
                self.pos += 2;
                return Some(TokenKind::ColonColon);
            }
            (b'.', Some(b'.')) => {
                self.pos += 2;
                return Some(TokenKind::DotDot);
            }
            (b'-', Some(b'>')) => {
                self.pos += 2;
                return Some(TokenKind::Arrow);
            }
            (b'=', Some(b'>')) => {
                self.pos += 2;
                return Some(TokenKind::FatArrow);
            }
            (b'=', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::EqEq);
            }
            (b'!', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::NotEq);
            }
            (b'<', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::LtEq);
            }
            (b'>', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::GtEq);
            }
            (b'&', Some(b'&')) => {
                self.pos += 2;
                return Some(TokenKind::AmpAmp);
            }
            (b'|', Some(b'|')) => {
                self.pos += 2;
                return Some(TokenKind::PipePipe);
            }
            (b'<', Some(b'<')) => {
                self.pos += 2;
                return Some(TokenKind::Shl);
            }
            (b'>', Some(b'>')) => {
                self.pos += 2;
                return Some(TokenKind::Shr);
            }
            (b'+', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::PlusEq);
            }
            (b'-', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::MinusEq);
            }
            (b'*', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::StarEq);
            }
            (b'/', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::SlashEq);
            }
            (b'%', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::PercentEq);
            }
            (b'&', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::AmpEq);
            }
            (b'|', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::PipeEq);
            }
            (b'^', Some(b'=')) => {
                self.pos += 2;
                return Some(TokenKind::CaretEq);
            }
            _ => {}
        }

        // 1-char tokens
        let kind = match b0 {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b',' => TokenKind::Comma,
            b';' => TokenKind::Semi,
            b':' => TokenKind::Colon,
            b'.' => TokenKind::Dot,
            b'?' => TokenKind::Question,
            b'#' => TokenKind::Hash,
            b'!' => TokenKind::Bang,
            b'@' => TokenKind::At,
            b'+' => TokenKind::Plus,
            b'-' => TokenKind::Minus,
            b'*' => TokenKind::Star,
            b'/' => TokenKind::Slash,
            b'%' => TokenKind::Percent,
            b'&' => TokenKind::Amp,
            b'|' => TokenKind::Pipe,
            b'^' => TokenKind::Caret,
            b'=' => TokenKind::Eq,
            b'<' => TokenKind::Lt,
            b'>' => TokenKind::Gt,
            _ => return None,
        };
        self.pos += 1;
        Some(kind)
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn keyword_or_ident(s: &str) -> TokenKind {
    match s {
        "fn" => TokenKind::Fn,
        "let" => TokenKind::Let,
        "mut" => TokenKind::Mut,
        "const" => TokenKind::Const,
        "struct" => TokenKind::Struct,
        "enum" => TokenKind::Enum,
        "impl" => TokenKind::Impl,
        "trait" => TokenKind::Trait,
        "type" => TokenKind::Type,
        "pub" => TokenKind::Pub,
        "mod" => TokenKind::Mod,
        "use" => TokenKind::Use,
        "extern" => TokenKind::Extern,
        "if" => TokenKind::If,
        "else" => TokenKind::Else,
        "match" => TokenKind::Match,
        "loop" => TokenKind::Loop,
        "while" => TokenKind::While,
        "for" => TokenKind::For,
        "in" => TokenKind::In,
        "break" => TokenKind::Break,
        "continue" => TokenKind::Continue,
        "return" => TokenKind::Return,
        "true" => TokenKind::True,
        "false" => TokenKind::False,
        "as" => TokenKind::As,
        "self" => TokenKind::SelfLower,
        "Self" => TokenKind::SelfUpper,
        "where" => TokenKind::Where,
        "ref" => TokenKind::Ref,
        "async" => TokenKind::Async,
        "await" => TokenKind::Await,
        _ => TokenKind::Ident(s.to_string()),
    }
}
