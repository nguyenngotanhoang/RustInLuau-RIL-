use std::collections::HashMap;
use std::path::Path;

use crate::ast::*;
use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::span::{SafetyMode, SourceMap, Span};
use crate::stdlib::ROBLOX_PRELUDE_SRC;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    Default,
    Module,
    Server,
    Client,
}

#[derive(Debug, Clone)]
pub struct CompileDirectives {
    pub safety_override: Option<SafetyMode>,
    pub native: bool,
    pub strict_luau: bool,
    pub is_module: bool,
    pub script_kind: ScriptKind,
}

impl Default for CompileDirectives {
    fn default() -> Self {
        Self {
            safety_override: None,
            native: true,
            strict_luau: true,
            is_module: false,
            script_kind: ScriptKind::Default,
        }
    }
}

pub fn expand_program(
    program: &mut Program,
    base_dir: Option<&Path>,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> CompileDirectives {
    let mut directives = CompileDirectives::default();

    for attr in &program.inner_attrs {
        match attr.name.as_str() {
            "safety" => {
                if let Some(AttrArg::Ident(mode_str)) = attr.args.first() {
                    if let Some(mode) = SafetyMode::parse(mode_str) {
                        directives.safety_override = Some(mode);
                    } else {
                        diags.push(
                            Diagnostic::error(
                                "E0001",
                                format!("unknown safety mode `{}`", mode_str),
                                attr.span,
                            )
                            .with_help("valid modes are `easy`, `ergonomic`, and `strict`"),
                        );
                    }
                }
            }
            "no_native" => directives.native = false,
            "no_strict" => directives.strict_luau = false,
            "module" | "library" | "server" | "roblox_server" | "client" | "roblox_client" => {
                let kind = match attr.name.as_str() {
                    "server" | "roblox_server" => ScriptKind::Server,
                    "client" | "roblox_client" => ScriptKind::Client,
                    _ => ScriptKind::Module,
                };
                if directives.script_kind != ScriptKind::Default && directives.script_kind != kind {
                    diags.push(Diagnostic::error(
                        "E0001",
                        "conflicting script kinds: choose one of #![module], #![server], or #![client]",
                        attr.span,
                    ));
                }
                directives.is_module = kind == ScriptKind::Module;
                directives.script_kind = kind;
            }
            _ => {}
        }
    }

    // 1. Check if `use roblox::...;` is requested, and inject roblox extern declarations
    let mut needs_roblox = false;
    for item in &program.items {
        if let Item::Use(u) = item {
            if u.path.first().map(|s| s.as_str()) == Some("roblox")
                || (u.path.len() >= 2 && u.path[0] == "std" && u.path[1] == "roblox")
            {
                needs_roblox = true;
            }
        }
    }
    if needs_roblox {
        let fid = sources.add_file("<stdlib/roblox>", ROBLOX_PRELUDE_SRC);
        let toks = Lexer::new(fid, ROBLOX_PRELUDE_SRC).tokenize(diags);
        let roblox_prog = Parser::new(toks, diags).parse_program();
        let mut new_items = roblox_prog.items;
        new_items.append(&mut program.items);
        program.items = new_items;
    }

    // 2. Load external `mod foo;` and flatten inline `mod foo { ... }` with prefixing + `use` imports
    let mut expanded_items = Vec::new();
    let mut module_exports: HashMap<String, Vec<String>> = HashMap::new();
    let old_items = std::mem::take(&mut program.items);

    for item in old_items {
        match item {
            Item::Mod(m) => {
                let sub_items = if let Some(inline) = m.items {
                    inline
                } else if let Some(dir) = base_dir {
                    load_mod_file(dir, &m.name, m.span, sources, diags)
                } else {
                    diags.push(Diagnostic::error(
                        "E0004",
                        format!("cannot resolve external module `mod {}` without base directory", m.name),
                        m.span,
                    ));
                    Vec::new()
                };
                let mut exports = Vec::new();
                for sub in sub_items {
                    if let Some(name) = item_name(&sub) {
                        exports.push(name);
                    }
                    expanded_items.push(sub);
                }
                module_exports.insert(m.name, exports);
            }
            other => expanded_items.push(other),
        }
    }

    // 3. Expand #[derive(Clone, PartialEq, Default, Debug)] into real impl blocks
    let mut derived_impls = Vec::new();
    for item in &expanded_items {
        match item {
            Item::Struct(s) => {
                let derives = collect_derives(&s.attrs);
                if derives.contains(&"Clone".to_string()) {
                    derived_impls.push(Item::Impl(generate_struct_clone(s)));
                }
                if derives.contains(&"PartialEq".to_string()) {
                    derived_impls.push(Item::Impl(generate_struct_partial_eq(s)));
                }
                if derives.contains(&"Default".to_string()) {
                    derived_impls.push(Item::Impl(generate_struct_default(s)));
                }
                if derives.contains(&"Debug".to_string()) {
                    derived_impls.push(Item::Impl(generate_struct_debug(s)));
                }
            }
            Item::Enum(e) => {
                let derives = collect_derives(&e.attrs);
                if derives.contains(&"Clone".to_string()) {
                    derived_impls.push(Item::Impl(generate_enum_clone(e)));
                }
                if derives.contains(&"PartialEq".to_string()) {
                    derived_impls.push(Item::Impl(generate_enum_partial_eq(e)));
                }
                if derives.contains(&"Debug".to_string()) {
                    derived_impls.push(Item::Impl(generate_enum_debug(e)));
                }
            }
            _ => {}
        }
    }

    let mut refresher = SpanRefresher::new(100_000);
    for item in &mut derived_impls {
        if let Item::Impl(imp) = item {
            refresher.refresh_impl(imp);
        }
    }

    expanded_items.extend(derived_impls);
    program.items = expanded_items;
    let _ = module_exports;
    directives
}

fn item_name(item: &Item) -> Option<String> {
    match item {
        Item::Fn(f) => Some(f.name.clone()),
        Item::Struct(s) => Some(s.name.clone()),
        Item::Enum(e) => Some(e.name.clone()),
        Item::Trait(t) => Some(t.name.clone()),
        Item::Const(c) => Some(c.name.clone()),
        Item::TypeAlias(t) => Some(t.name.clone()),
        _ => None,
    }
}

fn load_mod_file(
    dir: &Path,
    name: &str,
    span: Span,
    sources: &mut SourceMap,
    diags: &mut Diagnostics,
) -> Vec<Item> {
    let candidates = [
        dir.join(format!("{}.rsluau", name)),
        dir.join(format!("{}.rs", name)),
        dir.join(name).join("mod.rsluau"),
        dir.join(name).join("mod.rs"),
    ];
    for path in &candidates {
        sources.module_paths.push(path.clone());
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(src) => {
                    let fid = sources.add_file(path.display().to_string(), src.clone());
                    let toks = Lexer::new(fid, &src).tokenize(diags);
                    let prog = Parser::new(toks, diags).parse_program();
                    return prog.items;
                }
                Err(e) => {
                    diags.push(Diagnostic::error(
                        "E0004",
                        format!("failed to read module `{}`: {}", path.display(), e),
                        span,
                    ));
                    return Vec::new();
                }
            }
        }
    }
    diags.push(
        Diagnostic::error(
            "E0004",
            format!("module file not found for `mod {}`", name),
            span,
        )
        .with_help(format!("create `{}.rsluau` or `{}.rs` next to this file", name, name)),
    );
    Vec::new()
}

pub fn collect_derives(attrs: &[Attribute]) -> Vec<String> {
    let mut out = Vec::new();
    for attr in attrs {
        if attr.name == "derive" {
            for arg in &attr.args {
                if let AttrArg::Ident(id) = arg {
                    out.push(id.clone());
                }
            }
        }
    }
    out
}

pub fn has_attr(attrs: &[Attribute], name: &str) -> bool {
    attrs.iter().any(|a| a.name == name)
}

pub fn get_luau_global_attr(attrs: &[Attribute]) -> Option<String> {
    for attr in attrs {
        if attr.name == "luau" {
            for arg in &attr.args {
                if let AttrArg::NameValue(k, v) = arg {
                    if k == "global" || k == "name" {
                        return Some(v.clone());
                    }
                }
            }
        }
    }
    None
}

fn self_type_expr(s: &StructDecl) -> TypeExpr {
    let args = s
        .generics
        .iter()
        .map(|g| TypeExpr::Path {
            segments: vec![g.name.clone()],
            args: Vec::new(),
            span: g.span,
        })
        .collect();
    TypeExpr::Path {
        segments: vec![s.name.clone()],
        args,
        span: s.span,
    }
}

fn enum_type_expr(e: &EnumDecl) -> TypeExpr {
    let args = e
        .generics
        .iter()
        .map(|g| TypeExpr::Path {
            segments: vec![g.name.clone()],
            args: Vec::new(),
            span: g.span,
        })
        .collect();
    TypeExpr::Path {
        segments: vec![e.name.clone()],
        args,
        span: e.span,
    }
}

fn self_ref_param(span: Span) -> Param {
    Param {
        is_mut: false,
        name: "self".to_string(),
        ty: TypeExpr::Ref {
            is_mut: false,
            inner: Box::new(TypeExpr::SelfType(span)),
            span,
        },
        is_self: true,
        self_kind: Some(SelfKind::Ref),
        span,
    }
}

fn is_primitive_type_expr(ty: &TypeExpr) -> bool {
    matches!(
        ty,
        TypeExpr::Path { segments, args, .. }
            if segments.len() == 1 && args.is_empty() && matches!(
                segments[0].as_str(),
                "i8" | "i16" | "i32" | "i64" | "isize"
                | "u8" | "u16" | "u32" | "u64" | "usize"
                | "f32" | "f64" | "bool" | "char"
            )
    )
}

fn default_expr_for_type(ty: &TypeExpr, span: Span) -> Expr {
    if let TypeExpr::Path { segments, .. } = ty {
        if segments.len() == 1 {
            return match segments[0].as_str() {
                "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                    Expr {
                        kind: ExprKind::Int(0, Some(segments[0].clone())),
                        span,
                    }
                }
                "f32" | "f64" => Expr {
                    kind: ExprKind::Float(0.0, Some(segments[0].clone())),
                    span,
                },
                "bool" => Expr {
                    kind: ExprKind::Bool(false),
                    span,
                },
                "String" | "str" => Expr {
                    kind: ExprKind::Str(String::new()),
                    span,
                },
                "Option" => Expr {
                    kind: ExprKind::Ident("None".to_string()),
                    span,
                },
                "Vec" => Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(Expr {
                            kind: ExprKind::Path(vec!["Vec".to_string(), "new".to_string()], Vec::new()),
                            span,
                        }),
                        args: Vec::new(),
                    },
                    span,
                },
                "HashMap" => Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(Expr {
                            kind: ExprKind::Path(vec!["HashMap".to_string(), "new".to_string()], Vec::new()),
                            span,
                        }),
                        args: Vec::new(),
                    },
                    span,
                },
                other => Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(Expr {
                            kind: ExprKind::Path(vec![other.to_string(), "default".to_string()], Vec::new()),
                            span,
                        }),
                        args: Vec::new(),
                    },
                    span,
                },
            };
        }
    }
    Expr {
        kind: ExprKind::Unit,
        span,
    }
}

fn generate_struct_clone(s: &StructDecl) -> ImplBlock {
    let sp = s.span;
    let body_expr = match &s.kind {
        StructKind::Named(fields) => {
            let f_inits = fields
                .iter()
                .map(|f| {
                    let access = Expr {
                        kind: ExprKind::Field {
                            expr: Box::new(Expr {
                                kind: ExprKind::Ident("self".to_string()),
                                span: f.span,
                            }),
                            field: f.name.clone(),
                        },
                        span: f.span,
                    };
                    let val = if is_primitive_type_expr(&f.ty) {
                        access
                    } else {
                        Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(access),
                                method: "clone".to_string(),
                                turbofish: Vec::new(),
                                args: Vec::new(),
                            },
                            span: f.span,
                        }
                    };
                    (f.name.clone(), val)
                })
                .collect();
            Expr {
                kind: ExprKind::StructLit {
                    path: vec![s.name.clone()],
                    fields: f_inits,
                    rest: None,
                },
                span: sp,
            }
        }
        StructKind::Tuple(elems) => {
            let args = elems
                .iter()
                .enumerate()
                .map(|(i, ty)| {
                    let access = Expr {
                        kind: ExprKind::TupleIndex {
                            expr: Box::new(Expr {
                                kind: ExprKind::Ident("self".to_string()),
                                span: sp,
                            }),
                            index: i,
                        },
                        span: sp,
                    };
                    if is_primitive_type_expr(ty) {
                        access
                    } else {
                        Expr {
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(access),
                                method: "clone".to_string(),
                                turbofish: Vec::new(),
                                args: Vec::new(),
                            },
                            span: sp,
                        }
                    }
                })
                .collect();
            Expr {
                kind: ExprKind::Call {
                    callee: Box::new(Expr {
                        kind: ExprKind::Ident(s.name.clone()),
                        span: sp,
                    }),
                    args,
                },
                span: sp,
            }
        }
        StructKind::Unit => Expr {
            kind: ExprKind::Ident(s.name.clone()),
            span: sp,
        },
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: s.generics.clone(),
        trait_name: Some("Clone".to_string()),
        target_ty: self_type_expr(s),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "clone".to_string(),
            generics: Vec::new(),
            params: vec![self_ref_param(sp)],
            ret_ty: Some(TypeExpr::SelfType(sp)),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(body_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}

fn generate_struct_partial_eq(s: &StructDecl) -> ImplBlock {
    let sp = s.span;
    let cmp_expr = match &s.kind {
        StructKind::Named(fields) => {
            let mut acc: Option<Expr> = None;
            for f in fields {
                let lhs = Expr {
                    kind: ExprKind::Field {
                        expr: Box::new(Expr {
                            kind: ExprKind::Ident("self".to_string()),
                            span: f.span,
                        }),
                        field: f.name.clone(),
                    },
                    span: f.span,
                };
                let rhs = Expr {
                    kind: ExprKind::Field {
                        expr: Box::new(Expr {
                            kind: ExprKind::Ident("other".to_string()),
                            span: f.span,
                        }),
                        field: f.name.clone(),
                    },
                    span: f.span,
                };
                let eq = Expr {
                    kind: ExprKind::Binary {
                        op: BinOp::Eq,
                        left: Box::new(lhs),
                        right: Box::new(rhs),
                    },
                    span: f.span,
                };
                acc = Some(match acc {
                    None => eq,
                    Some(prev) => Expr {
                        kind: ExprKind::Binary {
                            op: BinOp::And,
                            left: Box::new(prev),
                            right: Box::new(eq),
                        },
                        span: sp,
                    },
                });
            }
            acc.unwrap_or(Expr {
                kind: ExprKind::Bool(true),
                span: sp,
            })
        }
        StructKind::Tuple(elems) => {
            let mut acc: Option<Expr> = None;
            for i in 0..elems.len() {
                let lhs = Expr {
                    kind: ExprKind::TupleIndex {
                        expr: Box::new(Expr {
                            kind: ExprKind::Ident("self".to_string()),
                            span: sp,
                        }),
                        index: i,
                    },
                    span: sp,
                };
                let rhs = Expr {
                    kind: ExprKind::TupleIndex {
                        expr: Box::new(Expr {
                            kind: ExprKind::Ident("other".to_string()),
                            span: sp,
                        }),
                        index: i,
                    },
                    span: sp,
                };
                let eq = Expr {
                    kind: ExprKind::Binary {
                        op: BinOp::Eq,
                        left: Box::new(lhs),
                        right: Box::new(rhs),
                    },
                    span: sp,
                };
                acc = Some(match acc {
                    None => eq,
                    Some(prev) => Expr {
                        kind: ExprKind::Binary {
                            op: BinOp::And,
                            left: Box::new(prev),
                            right: Box::new(eq),
                        },
                        span: sp,
                    },
                });
            }
            acc.unwrap_or(Expr {
                kind: ExprKind::Bool(true),
                span: sp,
            })
        }
        StructKind::Unit => Expr {
            kind: ExprKind::Bool(true),
            span: sp,
        },
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: s.generics.clone(),
        trait_name: Some("PartialEq".to_string()),
        target_ty: self_type_expr(s),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "eq".to_string(),
            generics: Vec::new(),
            params: vec![
                self_ref_param(sp),
                Param {
                    is_mut: false,
                    name: "other".to_string(),
                    ty: TypeExpr::Ref {
                        is_mut: false,
                        inner: Box::new(TypeExpr::SelfType(sp)),
                        span: sp,
                    },
                    is_self: false,
                    self_kind: None,
                    span: sp,
                },
            ],
            ret_ty: Some(TypeExpr::Path {
                segments: vec!["bool".to_string()],
                args: Vec::new(),
                span: sp,
            }),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(cmp_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}

fn generate_struct_default(s: &StructDecl) -> ImplBlock {
    let sp = s.span;
    let body_expr = match &s.kind {
        StructKind::Named(fields) => {
            let f_inits = fields
                .iter()
                .map(|f| (f.name.clone(), default_expr_for_type(&f.ty, f.span)))
                .collect();
            Expr {
                kind: ExprKind::StructLit {
                    path: vec![s.name.clone()],
                    fields: f_inits,
                    rest: None,
                },
                span: sp,
            }
        }
        StructKind::Tuple(elems) => {
            let args = elems
                .iter()
                .map(|ty| default_expr_for_type(ty, sp))
                .collect();
            Expr {
                kind: ExprKind::Call {
                    callee: Box::new(Expr {
                        kind: ExprKind::Ident(s.name.clone()),
                        span: sp,
                    }),
                    args,
                },
                span: sp,
            }
        }
        StructKind::Unit => Expr {
            kind: ExprKind::Ident(s.name.clone()),
            span: sp,
        },
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: s.generics.clone(),
        trait_name: Some("Default".to_string()),
        target_ty: self_type_expr(s),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "default".to_string(),
            generics: Vec::new(),
            params: Vec::new(),
            ret_ty: Some(TypeExpr::SelfType(sp)),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(body_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}

fn generate_struct_debug(s: &StructDecl) -> ImplBlock {
    let sp = s.span;
    let fmt_expr = match &s.kind {
        StructKind::Named(fields) => {
            let mut fmt_str = format!("{} {{{{ ", s.name);
            let mut args = Vec::new();
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    fmt_str.push_str(", ");
                }
                fmt_str.push_str(&format!("{}: {{}}", f.name));
                args.push(Expr {
                    kind: ExprKind::Field {
                        expr: Box::new(Expr {
                            kind: ExprKind::Ident("self".to_string()),
                            span: f.span,
                        }),
                        field: f.name.clone(),
                    },
                    span: f.span,
                });
            }
            fmt_str.push_str(" }}");
            let mut macro_args = vec![Expr {
                kind: ExprKind::Str(fmt_str),
                span: sp,
            }];
            macro_args.extend(args);
            Expr {
                kind: ExprKind::MacroCall {
                    name: "format".to_string(),
                    args: macro_args,
                    match_pat: None,
                },
                span: sp,
            }
        }
        StructKind::Tuple(elems) => {
            let mut fmt_str = format!("{}(", s.name);
            let mut args = Vec::new();
            for i in 0..elems.len() {
                if i > 0 {
                    fmt_str.push_str(", ");
                }
                fmt_str.push_str("{}");
                args.push(Expr {
                    kind: ExprKind::TupleIndex {
                        expr: Box::new(Expr {
                            kind: ExprKind::Ident("self".to_string()),
                            span: sp,
                        }),
                        index: i,
                    },
                    span: sp,
                });
            }
            fmt_str.push(')');
            let mut macro_args = vec![Expr {
                kind: ExprKind::Str(fmt_str),
                span: sp,
            }];
            macro_args.extend(args);
            Expr {
                kind: ExprKind::MacroCall {
                    name: "format".to_string(),
                    args: macro_args,
                    match_pat: None,
                },
                span: sp,
            }
        }
        StructKind::Unit => Expr {
            kind: ExprKind::Str(s.name.clone()),
            span: sp,
        },
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: s.generics.clone(),
        trait_name: Some("Debug".to_string()),
        target_ty: self_type_expr(s),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "debug_str".to_string(),
            generics: Vec::new(),
            params: vec![self_ref_param(sp)],
            ret_ty: Some(TypeExpr::Path {
                segments: vec!["String".to_string()],
                args: Vec::new(),
                span: sp,
            }),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(fmt_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}

fn generate_enum_clone(e: &EnumDecl) -> ImplBlock {
    let sp = e.span;
    let mut arms = Vec::new();
    for v in &e.variants {
        let path = vec![e.name.clone(), v.name.clone()];
        let (pat, body) = match &v.kind {
            VariantKind::Unit => (
                Pattern {
                    kind: PatternKind::Path(path.clone()),
                    span: v.span,
                },
                Expr {
                    kind: ExprKind::Path(path, Vec::new()),
                    span: v.span,
                },
            ),
            VariantKind::Tuple(tys) => {
                let pats: Vec<Pattern> = (0..tys.len())
                    .map(|i| Pattern {
                        kind: PatternKind::Ident {
                            is_mut: false,
                            name: format!("_f{}", i),
                        },
                        span: v.span,
                    })
                    .collect();
                let args: Vec<Expr> = tys
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| {
                        let id = Expr {
                            kind: ExprKind::Ident(format!("_f{}", i)),
                            span: v.span,
                        };
                        if is_primitive_type_expr(ty) {
                            id
                        } else {
                            Expr {
                                kind: ExprKind::MethodCall {
                                    receiver: Box::new(id),
                                    method: "clone".to_string(),
                                    turbofish: Vec::new(),
                                    args: Vec::new(),
                                },
                                span: v.span,
                            }
                        }
                    })
                    .collect();
                (
                    Pattern {
                        kind: PatternKind::TupleStruct {
                            path: path.clone(),
                            elems: pats,
                        },
                        span: v.span,
                    },
                    Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(Expr {
                                kind: ExprKind::Path(path, Vec::new()),
                                span: v.span,
                            }),
                            args,
                        },
                        span: v.span,
                    },
                )
            }
            VariantKind::Struct(fields) => {
                let fpats: Vec<(String, Pattern)> = fields
                    .iter()
                    .map(|f| {
                        (
                            f.name.clone(),
                            Pattern {
                                kind: PatternKind::Ident {
                                    is_mut: false,
                                    name: f.name.clone(),
                                },
                                span: f.span,
                            },
                        )
                    })
                    .collect();
                let finits: Vec<(String, Expr)> = fields
                    .iter()
                    .map(|f| {
                        let id = Expr {
                            kind: ExprKind::Ident(f.name.clone()),
                            span: f.span,
                        };
                        let val = if is_primitive_type_expr(&f.ty) {
                            id
                        } else {
                            Expr {
                                kind: ExprKind::MethodCall {
                                    receiver: Box::new(id),
                                    method: "clone".to_string(),
                                    turbofish: Vec::new(),
                                    args: Vec::new(),
                                },
                                span: f.span,
                            }
                        };
                        (f.name.clone(), val)
                    })
                    .collect();
                (
                    Pattern {
                        kind: PatternKind::Struct {
                            path: path.clone(),
                            fields: fpats,
                            has_rest: false,
                        },
                        span: v.span,
                    },
                    Expr {
                        kind: ExprKind::StructLit {
                            path,
                            fields: finits,
                            rest: None,
                        },
                        span: v.span,
                    },
                )
            }
        };
        arms.push(MatchArm {
            pat,
            guard: None,
            body,
            span: v.span,
        });
    }

    let match_expr = Expr {
        kind: ExprKind::Match {
            scrutinee: Box::new(Expr {
                kind: ExprKind::Ident("self".to_string()),
                span: sp,
            }),
            arms,
        },
        span: sp,
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: e.generics.clone(),
        trait_name: Some("Clone".to_string()),
        target_ty: enum_type_expr(e),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "clone".to_string(),
            generics: Vec::new(),
            params: vec![self_ref_param(sp)],
            ret_ty: Some(TypeExpr::SelfType(sp)),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(match_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}

fn generate_enum_partial_eq(e: &EnumDecl) -> ImplBlock {
    let sp = e.span;
    // Compare using runtime deep structural helper `_rs_eq(self, other)` via `==` on tuple
    let mut arms = Vec::new();
    for v in &e.variants {
        let path = vec![e.name.clone(), v.name.clone()];
        let (pat_a, pat_b, body) = match &v.kind {
            VariantKind::Unit => (
                Pattern {
                    kind: PatternKind::Path(path.clone()),
                    span: v.span,
                },
                Pattern {
                    kind: PatternKind::Path(path),
                    span: v.span,
                },
                Expr {
                    kind: ExprKind::Bool(true),
                    span: v.span,
                },
            ),
            VariantKind::Tuple(tys) => {
                let pa = (0..tys.len())
                    .map(|i| Pattern {
                        kind: PatternKind::Ident {
                            is_mut: false,
                            name: format!("_a{}", i),
                        },
                        span: v.span,
                    })
                    .collect();
                let pb = (0..tys.len())
                    .map(|i| Pattern {
                        kind: PatternKind::Ident {
                            is_mut: false,
                            name: format!("_b{}", i),
                        },
                        span: v.span,
                    })
                    .collect();
                let mut acc: Option<Expr> = None;
                for i in 0..tys.len() {
                    let eq = Expr {
                        kind: ExprKind::Binary {
                            op: BinOp::Eq,
                            left: Box::new(Expr {
                                kind: ExprKind::Ident(format!("_a{}", i)),
                                span: v.span,
                            }),
                            right: Box::new(Expr {
                                kind: ExprKind::Ident(format!("_b{}", i)),
                                span: v.span,
                            }),
                        },
                        span: v.span,
                    };
                    acc = Some(match acc {
                        None => eq,
                        Some(p) => Expr {
                            kind: ExprKind::Binary {
                                op: BinOp::And,
                                left: Box::new(p),
                                right: Box::new(eq),
                            },
                            span: v.span,
                        },
                    });
                }
                (
                    Pattern {
                        kind: PatternKind::TupleStruct {
                            path: path.clone(),
                            elems: pa,
                        },
                        span: v.span,
                    },
                    Pattern {
                        kind: PatternKind::TupleStruct { path, elems: pb },
                        span: v.span,
                    },
                    acc.unwrap_or(Expr {
                        kind: ExprKind::Bool(true),
                        span: v.span,
                    }),
                )
            }
            VariantKind::Struct(fields) => {
                let pa = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        (
                            f.name.clone(),
                            Pattern {
                                kind: PatternKind::Ident {
                                    is_mut: false,
                                    name: format!("_a{}", i),
                                },
                                span: f.span,
                            },
                        )
                    })
                    .collect();
                let pb = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        (
                            f.name.clone(),
                            Pattern {
                                kind: PatternKind::Ident {
                                    is_mut: false,
                                    name: format!("_b{}", i),
                                },
                                span: f.span,
                            },
                        )
                    })
                    .collect();
                let mut acc: Option<Expr> = None;
                for i in 0..fields.len() {
                    let eq = Expr {
                        kind: ExprKind::Binary {
                            op: BinOp::Eq,
                            left: Box::new(Expr {
                                kind: ExprKind::Ident(format!("_a{}", i)),
                                span: v.span,
                            }),
                            right: Box::new(Expr {
                                kind: ExprKind::Ident(format!("_b{}", i)),
                                span: v.span,
                            }),
                        },
                        span: v.span,
                    };
                    acc = Some(match acc {
                        None => eq,
                        Some(p) => Expr {
                            kind: ExprKind::Binary {
                                op: BinOp::And,
                                left: Box::new(p),
                                right: Box::new(eq),
                            },
                            span: v.span,
                        },
                    });
                }
                (
                    Pattern {
                        kind: PatternKind::Struct {
                            path: path.clone(),
                            fields: pa,
                            has_rest: false,
                        },
                        span: v.span,
                    },
                    Pattern {
                        kind: PatternKind::Struct {
                            path,
                            fields: pb,
                            has_rest: false,
                        },
                        span: v.span,
                    },
                    acc.unwrap_or(Expr {
                        kind: ExprKind::Bool(true),
                        span: v.span,
                    }),
                )
            }
        };
        arms.push(MatchArm {
            pat: Pattern {
                kind: PatternKind::Tuple(vec![pat_a, pat_b]),
                span: v.span,
            },
            guard: None,
            body,
            span: v.span,
        });
    }
    arms.push(MatchArm {
        pat: Pattern {
            kind: PatternKind::Wildcard,
            span: sp,
        },
        guard: None,
        body: Expr {
            kind: ExprKind::Bool(false),
            span: sp,
        },
        span: sp,
    });

    let match_expr = Expr {
        kind: ExprKind::Match {
            scrutinee: Box::new(Expr {
                kind: ExprKind::Tuple(vec![
                    Expr {
                        kind: ExprKind::Ident("self".to_string()),
                        span: sp,
                    },
                    Expr {
                        kind: ExprKind::Ident("other".to_string()),
                        span: sp,
                    },
                ]),
                span: sp,
            }),
            arms,
        },
        span: sp,
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: e.generics.clone(),
        trait_name: Some("PartialEq".to_string()),
        target_ty: enum_type_expr(e),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "eq".to_string(),
            generics: Vec::new(),
            params: vec![
                self_ref_param(sp),
                Param {
                    is_mut: false,
                    name: "other".to_string(),
                    ty: TypeExpr::Ref {
                        is_mut: false,
                        inner: Box::new(TypeExpr::SelfType(sp)),
                        span: sp,
                    },
                    is_self: false,
                    self_kind: None,
                    span: sp,
                },
            ],
            ret_ty: Some(TypeExpr::Path {
                segments: vec!["bool".to_string()],
                args: Vec::new(),
                span: sp,
            }),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(match_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}

fn generate_enum_debug(e: &EnumDecl) -> ImplBlock {
    let sp = e.span;
    let mut arms = Vec::new();
    for v in &e.variants {
        let path = vec![e.name.clone(), v.name.clone()];
        let (pat, body) = match &v.kind {
            VariantKind::Unit => (
                Pattern {
                    kind: PatternKind::Path(path),
                    span: v.span,
                },
                Expr {
                    kind: ExprKind::Str(format!("{}::{}", e.name, v.name)),
                    span: v.span,
                },
            ),
            VariantKind::Tuple(tys) => {
                let pats: Vec<Pattern> = (0..tys.len())
                    .map(|i| Pattern {
                        kind: PatternKind::Ident {
                            is_mut: false,
                            name: format!("_f{}", i),
                        },
                        span: v.span,
                    })
                    .collect();
                let mut fmt_str = format!("{}::{}(", e.name, v.name);
                let mut margs = Vec::new();
                for i in 0..tys.len() {
                    if i > 0 {
                        fmt_str.push_str(", ");
                    }
                    fmt_str.push_str("{}");
                    margs.push(Expr {
                        kind: ExprKind::Ident(format!("_f{}", i)),
                        span: v.span,
                    });
                }
                fmt_str.push(')');
                let mut all_args = vec![Expr {
                    kind: ExprKind::Str(fmt_str),
                    span: v.span,
                }];
                all_args.extend(margs);
                (
                    Pattern {
                        kind: PatternKind::TupleStruct { path, elems: pats },
                        span: v.span,
                    },
                    Expr {
                        kind: ExprKind::MacroCall {
                            name: "format".to_string(),
                            args: all_args,
                            match_pat: None,
                        },
                        span: v.span,
                    },
                )
            }
            VariantKind::Struct(fields) => {
                let fpats: Vec<(String, Pattern)> = fields
                    .iter()
                    .map(|f| {
                        (
                            f.name.clone(),
                            Pattern {
                                kind: PatternKind::Ident {
                                    is_mut: false,
                                    name: f.name.clone(),
                                },
                                span: f.span,
                            },
                        )
                    })
                    .collect();
                let mut fmt_str = format!("{}::{} {{{{ ", e.name, v.name);
                let mut margs = Vec::new();
                for (i, f) in fields.iter().enumerate() {
                    if i > 0 {
                        fmt_str.push_str(", ");
                    }
                    fmt_str.push_str(&format!("{}: {{}}", f.name));
                    margs.push(Expr {
                        kind: ExprKind::Ident(f.name.clone()),
                        span: f.span,
                    });
                }
                fmt_str.push_str(" }}");
                let mut all_args = vec![Expr {
                    kind: ExprKind::Str(fmt_str),
                    span: v.span,
                }];
                all_args.extend(margs);
                (
                    Pattern {
                        kind: PatternKind::Struct {
                            path,
                            fields: fpats,
                            has_rest: false,
                        },
                        span: v.span,
                    },
                    Expr {
                        kind: ExprKind::MacroCall {
                            name: "format".to_string(),
                            args: all_args,
                            match_pat: None,
                        },
                        span: v.span,
                    },
                )
            }
        };
        arms.push(MatchArm {
            pat,
            guard: None,
            body,
            span: v.span,
        });
    }

    let match_expr = Expr {
        kind: ExprKind::Match {
            scrutinee: Box::new(Expr {
                kind: ExprKind::Ident("self".to_string()),
                span: sp,
            }),
            arms,
        },
        span: sp,
    };

    ImplBlock {
        attrs: Vec::new(),
        generics: e.generics.clone(),
        trait_name: Some("Debug".to_string()),
        target_ty: enum_type_expr(e),
        methods: vec![FnDecl {
            attrs: Vec::new(),
            is_pub: true,
            is_async: false,
            name: "debug_str".to_string(),
            generics: Vec::new(),
            params: vec![self_ref_param(sp)],
            ret_ty: Some(TypeExpr::Path {
                segments: vec!["String".to_string()],
                args: Vec::new(),
                span: sp,
            }),
            body: Some(Block {
                stmts: Vec::new(),
                tail: Some(Box::new(match_expr)),
                span: sp,
            }),
            span: sp,
        }],
        span: sp,
    }
}
