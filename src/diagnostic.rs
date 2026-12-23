use crate::span::{SourceMap, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
}

#[derive(Debug, Clone)]
pub struct Label {
    pub span: Span,
    pub message: String,
    pub primary: bool,
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub level: Level,
    pub code: Option<&'static str>,
    pub message: String,
    pub labels: Vec<Label>,
    pub help: Vec<String>,
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self {
            level: Level::Error,
            code: Some(code),
            message: message.into(),
            labels: vec![Label {
                span,
                message: String::new(),
                primary: true,
            }],
            help: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>, span: Span) -> Self {
        Self {
            level: Level::Warning,
            code: Some(code),
            message: message.into(),
            labels: vec![Label {
                span,
                message: String::new(),
                primary: true,
            }],
            help: Vec::new(),
            notes: Vec::new(),
        }
    }

    pub fn with_label(mut self, message: impl Into<String>) -> Self {
        if let Some(first) = self.labels.first_mut() {
            first.message = message.into();
        }
        self
    }

    pub fn with_secondary(mut self, span: Span, message: impl Into<String>) -> Self {
        self.labels.push(Label {
            span,
            message: message.into(),
            primary: false,
        });
        self
    }

    pub fn with_help(mut self, msg: impl Into<String>) -> Self {
        self.help.push(msg.into());
        self
    }

    pub fn with_note(mut self, msg: impl Into<String>) -> Self {
        self.notes.push(msg.into());
        self
    }

    pub fn render(&self, sources: &SourceMap, color: bool) -> String {
        let (red, yellow, blue, cyan, bold, reset) = if color {
            (
                "\x1b[1;31m",
                "\x1b[1;33m",
                "\x1b[1;34m",
                "\x1b[1;36m",
                "\x1b[1m",
                "\x1b[0m",
            )
        } else {
            ("", "", "", "", "", "")
        };

        let mut out = String::new();
        let (lvl_color, lvl_str) = match self.level {
            Level::Error => (red, "error"),
            Level::Warning => (yellow, "warning"),
        };

        if let Some(code) = self.code {
            out.push_str(&format!(
                "{lvl_color}{lvl_str}[{code}]{reset}{bold}: {}{reset}\n",
                self.message
            ));
        } else {
            out.push_str(&format!(
                "{lvl_color}{lvl_str}{reset}{bold}: {}{reset}\n",
                self.message
            ));
        }

        for label in &self.labels {
            if let Some(file) = sources.get(label.span.file_id) {
                let (line, col) = file.line_col(label.span.start);
                let (end_line, end_col) = file.line_col(label.span.end);
                let line_str = format!("{}", line);
                let pad = " ".repeat(line_str.len());

                if label.primary {
                    out.push_str(&format!(
                        "{pad}{blue}-->{reset} {}:{}:{}\n",
                        file.name, line, col
                    ));
                } else {
                    out.push_str(&format!(
                        "{pad}{blue}:::{reset} {}:{}:{}\n",
                        file.name, line, col
                    ));
                }
                out.push_str(&format!("{pad} {blue}|{reset}\n"));
                let text = file.line_text(line);
                out.push_str(&format!("{blue}{line_str} |{reset} {text}\n"));

                let width = if end_line == line && end_col > col {
                    (end_col - col).max(1)
                } else {
                    1
                };
                let caret_pad = " ".repeat(col.saturating_sub(1));
                let (marker, mcolor) = if label.primary {
                    ("^".repeat(width), lvl_color)
                } else {
                    ("-".repeat(width), blue)
                };
                if label.message.is_empty() {
                    out.push_str(&format!("{pad} {blue}|{reset} {caret_pad}{mcolor}{marker}{reset}\n"));
                } else {
                    out.push_str(&format!(
                        "{pad} {blue}|{reset} {caret_pad}{mcolor}{marker} {}{reset}\n",
                        label.message
                    ));
                }
            }
        }

        for note in &self.notes {
            out.push_str(&format!("  {blue}= note:{reset} {note}\n"));
        }
        for help in &self.help {
            out.push_str(&format!("  {cyan}= help:{reset} {help}\n"));
        }

        out
    }
}

#[derive(Debug, Default, Clone)]
pub struct Diagnostics {
    pub items: Vec<Diagnostic>,
}

impl Diagnostics {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn push(&mut self, d: Diagnostic) {
        self.items.push(d);
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.level == Level::Error)
    }

    pub fn error_count(&self) -> usize {
        self.items.iter().filter(|d| d.level == Level::Error).count()
    }

    pub fn render_all(&self, sources: &SourceMap, color: bool) -> String {
        let mut s = String::new();
        for d in &self.items {
            s.push_str(&d.render(sources, color));
            s.push('\n');
        }
        s
    }
}

/// Detailed explanations for `rsluau explain <CODE>`.
pub fn explain_code(code: &str) -> Option<&'static str> {
    match code.to_ascii_uppercase().as_str() {
        "E0001" => Some(
            "E0001: Syntax / Lexer error.\n\
             The parser encountered an unexpected token or malformed literal.\n\
             Tip: Check missing semicolons `;`, braces `{}`, or mismatched parentheses.",
        ),
        "E0002" => Some(
            "E0002: Type mismatch.\n\
             An expression has a different static type than what was expected.\n\
             Example:\n  let x: i32 = \"hello\"; // expected i32, found String\n\
             In Luau output, RustInLuau emits strict types (`--!strict`) so numeric/string bugs\n\
             are caught before running your game or script.",
        ),
        "E0003" => Some(
            "E0003: Cannot mutate immutable variable or field.\n\
             Variables in RustInLuau are immutable by default for safety and clarity.\n\
             Fix: Declare the binding with `let mut x = ...;` or take `&mut self` in methods.",
        ),
        "E0004" => Some(
            "E0004: Unknown identifier, type, or module item.\n\
             The name is not defined in the current scope.\n\
             Fix: Check spelling, `use` imports, or `extern \"luau\"` declarations.",
        ),
        "E0005" => Some(
            "E0005: Non-exhaustive `match` expression.\n\
             Every possible case (such as all variants of an `enum`, or both `Some`/`None`)\n\
             must be handled in a `match` expression.\n\
             Fix: Add arms for the missing variants or add a wildcard arm `_ => ...`.",
        ),
        "E0006" => Some(
            "E0006: Invalid `?` operator usage.\n\
             The `?` operator can only be used inside a function returning `Option<T>` or `Result<T, E>`\n\
             matching the expression being unwrapped.\n\
             It compiles to a zero-overhead early `if _try._tag == \"Err\" then return ... end` in Luau.",
        ),
        "E0007" => Some(
            "E0007: Trait bound not satisfied or missing trait method.\n\
             A generic type argument or `impl Trait for Type` block does not satisfy the trait contract.",
        ),
        "E0008" => Some(
            "E0008: Invalid `#[packed]` struct field type.\n\
             `#[packed]` structs are laid out contiguously inside a Luau `buffer` for maximum `--!native` speed.\n\
             Allowed field types: `u8`, `i8`, `u16`, `i16`, `u32`, `i32`, `f32`, `f64`, `bool`, or another `#[packed]` struct.",
        ),
        "E0009" => Some(
            "E0009: `.await` used outside an `async fn`.\n\
             In RustInLuau, `.await` suspends the enclosing Roblox task / Luau coroutine until a `Future<T>` or `TaskHandle<T>` completes.\n\
             Fix: Mark the enclosing function as `async fn` (or spawn it with `spawn!(...)`).",
        ),
        "E0010" => Some(
            "E0010: Roblox API used on the wrong side of the client/server boundary.\n\
             Use FireServer and OnClientEvent on the client. Use FireClient, FireAllClients,\n\
             OnServerEvent and DataStore operations on the server.",
        ),
        "E0020" => Some(
            "E0020: Use of moved value (active in `ergonomic` and `strict` modes).\n\
             Non-Copy values (like `String`, `Vec<T>`, `HashMap`, and non-Copy structs) transfer ownership\n\
             when assigned or passed by value.\n\
             Fixes:\n\
               1. Borrow instead of moving: pass `&value`.\n\
               2. Explicitly duplicate: call `value.clone()`.\n\
               3. For small plain-data structs, add `#[derive(Copy, Clone)]`.\n\
               4. Or switch to `--safety=easy` while learning.",
        ),
        "E0021" => Some(
            "E0021: Cannot borrow as mutable because it is already borrowed as immutable (`strict` mode).\n\
             Rust's Aliasing XOR Mutability rule prevents mutating data while readers hold references to it.\n\
             Fix: Finish using the shared `&T` reference before creating `&mut T`.",
        ),
        "E0022" => Some(
            "E0022: Cannot borrow as mutable more than once at a time (`strict` mode).\n\
             Only one active `&mut T` reference to a value may exist at any moment.\n\
             Fix: End the first mutable borrow before taking a second `&mut`.",
        ),
        "E0023" => Some(
            "E0023: Cannot borrow as immutable because it is currently mutably borrowed (`strict` mode).\n\
             Fix: Finish using the `&mut T` borrow before reading through `&T`.",
        ),
        "E0024" => Some(
            "E0024: Cannot mutate value while it is borrowed (`strict` mode).\n\
             Fix: Mutate through the active `&mut` reference or wait until the borrow ends.",
        ),
        "E0025" => Some(
            "E0025: Cannot move value while it is borrowed (`strict` mode).\n\
             Moving a value invalidates active borrows pointing to it.\n\
             Fix: Clone the value or finish using the borrow before moving.",
        ),
        "E0026" => Some(
            "E0026: Cannot return a reference to a local variable (`strict` mode).\n\
             Local variables are destroyed when the function returns, which would create a dangling reference.\n\
             Fix: Return the owned value `T` instead of `&T` / `&mut T`.",
        ),
        "E0027" => Some(
            "E0027: Cannot borrow immutable binding as mutable (`strict` mode).\n\
             Fix: Declare the variable with `let mut`.",
        ),
        _ => None,
    }
}

pub fn all_error_codes() -> &'static [(&'static str, &'static str, &'static str)] {
    &[
        ("E0001", "Syntax", "Syntax / lexer error"),
        ("E0002", "Types", "Static type mismatch"),
        ("E0003", "Types", "Cannot mutate immutable binding or field"),
        ("E0004", "Types", "Unknown identifier, field, type, or module"),
        ("E0005", "Types", "Non-exhaustive `match` expression"),
        ("E0006", "Types", "Invalid `?` operator usage"),
        ("E0007", "Traits", "Unsatisfied trait bound or missing trait method"),
        ("E0008", "Packed", "Unsupported field type in `#[packed]` buffer struct"),
        ("E0009", "Async", "`.await` used outside an `async fn`"),
        ("E0010", "Roblox", "API unavailable in the declared script kind"),
        ("E0020", "Ownership", "Use of moved value (`ergonomic` & `strict`)"),
        ("E0021", "Borrow", "Mutable borrow while immutably borrowed (`strict`)"),
        ("E0022", "Borrow", "Double mutable borrow at the same time (`strict`)"),
        ("E0023", "Borrow", "Immutable borrow while mutably borrowed (`strict`)"),
        ("E0024", "Borrow", "Mutation while value is borrowed (`strict`)"),
        ("E0025", "Borrow", "Move out of value while borrowed (`strict`)"),
        ("E0026", "Borrow", "Returning reference to local variable (`strict`)"),
        ("E0027", "Borrow", "Mutable borrow of immutable binding (`strict`)"),
    ]
}
