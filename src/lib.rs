pub mod ast;
pub mod borrowcheck;
pub mod cli;
pub mod codegen;
pub mod diagnostic;
pub mod expand;
pub mod lexer;
pub mod optimize;
pub mod parser;
pub mod span;
pub mod stdlib;
pub mod token;
pub mod typecheck;
pub mod types;

use std::path::Path;
use std::time::Instant;

use crate::borrowcheck::BorrowChecker;
use crate::codegen::{CodegenOptions, LuauCodegen};
use crate::diagnostic::Diagnostics;
use crate::expand::{expand_program, ScriptKind};
use crate::lexer::Lexer;
use crate::optimize::{optimize_program, OptLevel, OptStats};
use crate::parser::Parser;
use crate::span::{SafetyMode, SourceMap};
use crate::typecheck::TypeChecker;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitKind {
    Luau,
    Ast,
    Tokens,
}

impl EmitKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "luau" | "lua" => Some(Self::Luau),
            "ast" => Some(Self::Ast),
            "tokens" | "tok" => Some(Self::Tokens),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompileOptions {
    /// If `Some`, overrides any `#![safety(...)]` in the source file.
    pub force_safety: Option<SafetyMode>,
    /// Default safety mode when neither CLI nor file specifies one (`Ergonomic`).
    pub default_safety: SafetyMode,
    /// Optimization level (`O0`, `O1`, `O2` default).
    pub opt_level: OptLevel,
    /// Emit educational `-- [rsluau]` annotations in generated Luau.
    pub annotate: bool,
    /// Strip comments and blank lines for compact deployable Luau.
    pub minify: bool,
    /// Force module output (`return { ... }`) instead of auto-calling `main()`.
    pub force_module: bool,
    /// Force disabling `--!native` header.
    pub no_native: bool,
    /// What representation to emit (`Luau`, `Ast`, `Tokens`).
    pub emit: EmitKind,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            force_safety: None,
            default_safety: SafetyMode::Ergonomic,
            opt_level: OptLevel::O2,
            annotate: false,
            minify: false,
            force_module: false,
            no_native: false,
            emit: EmitKind::Luau,
        }
    }
}

#[derive(Debug)]
pub struct CompileOutput {
    pub luau_code: String,
    pub safety_used: SafetyMode,
    pub opt_level: OptLevel,
    pub script_kind: ScriptKind,
    pub stats: OptStats,
    pub compile_ms: f64,
    pub diagnostics: Diagnostics,
    pub sources: SourceMap,
}

pub fn compile_source(
    filename: &str,
    source: &str,
    base_dir: Option<&Path>,
    options: &CompileOptions,
) -> CompileOutput {
    let t0 = Instant::now();
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let fid = sources.add_file(filename, source);

    // 1. Lex
    let tokens = Lexer::new(fid, source).tokenize(&mut diags);
    if options.emit == EmitKind::Tokens {
        let mut dump = String::new();
        for tok in &tokens {
            dump.push_str(&format!("{:?} @ {}..{}\n", tok.kind, tok.span.start, tok.span.end));
        }
        return CompileOutput {
            luau_code: dump,
            safety_used: options.force_safety.unwrap_or(options.default_safety),
            opt_level: options.opt_level,
            script_kind: ScriptKind::Default,
            stats: OptStats::default(),
            compile_ms: t0.elapsed().as_secs_f64() * 1000.0,
            diagnostics: diags,
            sources,
        };
    }

    // 2. Parse
    let mut program = Parser::new(tokens, &mut diags).parse_program();
    if options.emit == EmitKind::Ast {
        return CompileOutput {
            luau_code: format!("{:#?}\n", program),
            safety_used: options.force_safety.unwrap_or(options.default_safety),
            opt_level: options.opt_level,
            script_kind: ScriptKind::Default,
            stats: OptStats::default(),
            compile_ms: t0.elapsed().as_secs_f64() * 1000.0,
            diagnostics: diags,
            sources,
        };
    }

    // 3. Expand modules, Roblox prelude, derives, and file directives
    let mut directives = expand_program(&mut program, base_dir, &mut sources, &mut diags);
    if options.force_module {
        directives.is_module = true;
        directives.script_kind = ScriptKind::Module;
    }
    if options.no_native {
        directives.native = false;
    }

    let safety_used = options
        .force_safety
        .or(directives.safety_override)
        .unwrap_or(options.default_safety);

    // 4. Static Type Check, Trait Resolution, Mutability, Exhaustive Match
    let type_table = TypeChecker::new(&mut diags)
        .with_script_kind(directives.script_kind)
        .check_program(&mut program);

    // 5. Progressive 3-Tier Ownership & Borrow Checker
    let moved_vars =
        BorrowChecker::new(safety_used, &type_table, &mut diags).check_program(&program);

    let script_kind = directives.script_kind;
    if diags.has_errors() {
        return CompileOutput {
            luau_code: String::new(),
            safety_used,
            opt_level: options.opt_level,
            script_kind,
            stats: OptStats::default(),
            compile_ms: t0.elapsed().as_secs_f64() * 1000.0,
            diagnostics: diags,
            sources,
        };
    }

    // 6. Optimize (Constant folding, Monomorphization, Iterator Fusion, Loop Buffer Hoisting, DCE)
    let opt_info = optimize_program(
        &mut program,
        &type_table,
        moved_vars,
        options.opt_level,
        directives.is_module,
    );
    let stats = opt_info.stats.clone();

    // 7. Emit clean --!strict --!native Luau code
    let codegen_opts = CodegenOptions {
        directives,
        annotate: options.annotate,
        minify: options.minify,
        opt_level: options.opt_level,
        safety_label: safety_used.as_str().to_string(),
    };
    let luau_code = LuauCodegen::new(&type_table, &opt_info, codegen_opts).generate(&program);

    CompileOutput {
        luau_code,
        safety_used,
        opt_level: options.opt_level,
        script_kind,
        stats,
        compile_ms: t0.elapsed().as_secs_f64() * 1000.0,
        diagnostics: diags,
        sources,
    }
}
