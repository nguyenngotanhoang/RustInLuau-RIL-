use crate::span::Span;

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Literals
    Int(i64, Option<String>),    // e.g. 42, 42i32, 0xffu32
    Float(f64, Option<String>),  // e.g. 3.14, 1.5f32
    Str(String),                 // "hello"
    Char(char),                  // 'a'
    Ident(String),
    Lifetime(String),            // 'outer (loop labels)

    // Keywords
    Fn,
    Let,
    Mut,
    Const,
    Struct,
    Enum,
    Impl,
    Trait,
    Type,
    Pub,
    Mod,
    Use,
    Extern,
    If,
    Else,
    Match,
    Loop,
    While,
    For,
    In,
    Break,
    Continue,
    Return,
    True,
    False,
    As,
    SelfLower, // self
    SelfUpper, // Self
    Where,
    Ref,
    Async,
    Await,

    // Punctuation & Operators
    LParen,     // (
    RParen,     // )
    LBrace,     // {
    RBrace,     // }
    LBracket,   // [
    RBracket,   // ]
    Comma,      // ,
    Semi,       // ;
    Colon,      // :
    ColonColon, // ::
    Dot,        // .
    DotDot,     // ..
    DotDotEq,   // ..=
    Arrow,      // ->
    FatArrow,   // =>
    Question,   // ?
    Hash,       // #
    Bang,       // !
    At,         // @

    Plus,       // +
    Minus,      // -
    Star,       // *
    Slash,      // /
    Percent,    // %
    Amp,        // &
    AmpAmp,     // &&
    Pipe,       // |
    PipePipe,   // ||
    Caret,      // ^
    Shl,        // <<
    Shr,        // >>

    Eq,         // =
    EqEq,       // ==
    NotEq,      // !=
    Lt,         // <
    LtEq,       // <=
    Gt,         // >
    GtEq,       // >=

    PlusEq,     // +=
    MinusEq,    // -=
    StarEq,     // *=
    SlashEq,    // /=
    PercentEq,  // %=
    AmpEq,      // &=
    PipeEq,     // |=
    CaretEq,    // ^=
    ShlEq,      // <<=
    ShrEq,      // >>=

    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}
