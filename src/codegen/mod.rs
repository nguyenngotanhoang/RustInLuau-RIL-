mod expr;
mod iter;
mod prelude;
mod stmt;

use std::collections::HashMap;
use std::fmt::Write;

use crate::ast::*;
use crate::expand::CompileDirectives;
use crate::optimize::{LoopBufferHoist, OptLevel, OptimizationInfo};
use crate::span::Span;
use crate::typecheck::type_owner_name;
use crate::types::{PackedField, PackedLayout, PackedPrim, Type, TypeTable};

use self::prelude::PreludeFlags;

#[derive(Debug, Clone)]
pub struct CodegenOptions {
    pub directives: CompileDirectives,
    pub annotate: bool,
    pub minify: bool,
    pub opt_level: OptLevel,
    pub safety_label: String,
}

pub struct LuauCodegen<'a> {
    pub(crate) types: &'a TypeTable,
    pub(crate) opt: &'a OptimizationInfo,
    pub(crate) opts: CodegenOptions,
    pub(crate) body_buf: String,
    pub(crate) indent: usize,
    pub(crate) tmp_counter: usize,
    pub(crate) prelude: PreludeFlags,
    /// Lexical scopes holding Drop variables: Vec<(luau_var_name, owner_type_name)>
    pub(crate) drop_scopes: Vec<Vec<(String, String)>>,
    pub(crate) current_fn_key: String,
    pub(crate) current_subst: HashMap<String, Type>,
    pub(crate) current_owner: Option<String>,
    pub(crate) loop_result_var: Vec<Option<String>>,
    pub(crate) loop_labels: Vec<(Option<String>, Option<String>)>,
    pub(crate) var_renames: HashMap<String, String>,
    /// Active hoisted BufferVec loop contexts: (bv_name, index_var) -> (buf_local, off_local)
    pub(crate) active_hoists: Vec<LoopBufferHoist>,
}

impl<'a> LuauCodegen<'a> {
    pub fn new(types: &'a TypeTable, opt: &'a OptimizationInfo, opts: CodegenOptions) -> Self {
        Self {
            types,
            opt,
            opts,
            body_buf: String::with_capacity(8192),
            indent: 0,
            tmp_counter: 0,
            prelude: PreludeFlags::default(),
            drop_scopes: Vec::new(),
            current_fn_key: String::new(),
            current_subst: HashMap::new(),
            current_owner: None,
            loop_result_var: Vec::new(),
            loop_labels: Vec::new(),
            var_renames: HashMap::new(),
            active_hoists: Vec::new(),
        }
    }

    pub fn generate(mut self, program: &Program) -> String {
        self.scan_used_prelude_types();
        self.emit_type_declarations(program);
        self.emit_constants(program);

        // Emit reachable inherent & trait impl methods
        let mut exported_names: Vec<String> = Vec::new();
        for item in &program.items {
            if let Item::Impl(imp) = item {
                let owner = match &imp.target_ty {
                    TypeExpr::Path { segments, .. } => segments.last().cloned().unwrap_or_default(),
                    _ => String::new(),
                };
                self.current_owner = Some(owner.clone());
                for m in &imp.methods {
                    let key = format!("{}__{}", owner, m.name);
                    if self.is_fn_reachable(&key) {
                        self.emit_function(m, Some(&owner), &HashMap::new());
                    }
                }
                self.current_owner = None;
            }
        }

        // Emit reachable monomorphized generic functions
        for mf in &self.opt.monomorphized_fns {
            if !self.is_fn_reachable(&mf.mangled_name) {
                continue;
            }
            if self.opts.annotate && !self.opts.minify {
                self.writeln(&format!(
                    "-- [rsluau] monomorphized specialization `{}`",
                    mf.mangled_name
                ));
            }
            self.emit_function(&mf.decl, None, &mf.subst);
        }

        // Emit reachable non-generic top-level functions
        let mut has_main = false;
        for item in &program.items {
            if let Item::Fn(f) = item {
                if !f.generics.is_empty() {
                    continue;
                }
                if f.name == "main" {
                    has_main = true;
                }
                if f.is_pub {
                    exported_names.push(f.name.clone());
                }
                if self.is_fn_reachable(&f.name) {
                    self.emit_function(f, None, &HashMap::new());
                }
            }
        }

        // Module export table or entrypoint call
        if self.opts.directives.is_module {
            self.writeln("return {");
            self.indent += 1;
            for name in &exported_names {
                let esc = escape_ident(name);
                self.writeln(&format!("{esc} = {esc},"));
            }
            self.indent -= 1;
            self.writeln("}");
        } else if has_main {
            self.writeln("main()");
        }

        let mut out = String::with_capacity(self.body_buf.len() + 2048);
        if self.opts.directives.strict_luau {
            out.push_str("--!strict\n");
        }
        if self.opts.directives.native {
            out.push_str("--!native\n");
        }
        let _ = writeln!(out, "--!optimize {}", self.opts.opt_level.as_num().min(2));
        if !self.opts.minify {
            let _ = writeln!(
                out,
                "-- Generated by RustInLuau (rsluau) | safety={} | -O{}",
                self.opts.safety_label,
                self.opts.opt_level.as_num()
            );
            out.push('\n');
        }

        out.push_str(&self.prelude.render());
        out.push_str(&self.body_buf);

        if self.opts.minify {
            minify_luau(&out)
        } else {
            out
        }
    }

    pub(crate) fn is_fn_reachable(&self, key: &str) -> bool {
        match &self.opt.reachable_fns {
            Some(set) => set.contains(key),
            None => true,
        }
    }

    fn scan_used_prelude_types(&mut self) {
        for ty in self.types.expr_types.values() {
            self.mark_prelude_types_only(ty);
        }
        for sig in self.types.functions.values().chain(self.types.methods.values()) {
            self.mark_prelude_types_only(&sig.ret);
            for (_, pty, _) in &sig.params {
                self.mark_prelude_types_only(pty);
            }
        }
        for s in self.types.structs.values() {
            for (_, ft) in &s.fields {
                self.mark_prelude_types_only(ft);
            }
        }
    }

    fn mark_prelude_types_only(&mut self, ty: &Type) {
        match ty {
            Type::Option(i) => {
                self.prelude.option_type = true;
                self.mark_prelude_types_only(i);
            }
            Type::Result(o, e) => {
                self.prelude.result_type = true;
                self.mark_prelude_types_only(o);
                self.mark_prelude_types_only(e);
            }
            Type::BufferVec(e) => {
                self.prelude.bufvec_type = true;
                self.mark_prelude_types_only(e);
            }
            Type::Vec(e) | Type::Array(e, _) | Type::Iterator(e) | Type::Range(e) | Type::Future(e) => {
                self.mark_prelude_types_only(e);
            }
            Type::TaskHandle(e) => {
                self.prelude.async_type = true;
                self.mark_prelude_types_only(e);
            }
            Type::HashMap(k, v) => {
                self.mark_prelude_types_only(k);
                self.mark_prelude_types_only(v);
            }
            Type::Ref { inner, .. } => self.mark_prelude_types_only(inner),
            Type::Tuple(ts) => {
                for t in ts {
                    self.mark_prelude_types_only(t);
                }
            }
            _ => {}
        }
    }

    fn emit_type_declarations(&mut self, program: &Program) {
        for item in &program.items {
            match item {
                Item::Struct(s) => {
                    if let Some(layout) = self.types.packed_layouts.get(&s.name) {
                        if self.opts.annotate && !self.opts.minify {
                            let fields_desc: Vec<String> = layout
                                .fields
                                .iter()
                                .map(|f| format!("{}@{}", f.name, f.offset))
                                .collect();
                            self.writeln(&format!(
                                "-- [rsluau] #[packed] struct {} (stride={}B, align={}B): {}",
                                s.name,
                                layout.stride,
                                layout.align,
                                fields_desc.join(", ")
                            ));
                        }
                        self.writeln(&format!("export type {} = buffer", s.name));
                    } else if let Some(sinfo) = self.types.structs.get(&s.name) {
                        let gparams = if sinfo.generics.is_empty() {
                            String::new()
                        } else {
                            format!("<{}>", sinfo.generics.join(", "))
                        };
                        let fields: Vec<String> = sinfo
                            .fields
                            .iter()
                            .map(|(fnm, fty)| {
                                format!("{}: {}", escape_field(fnm), self.luau_type(fty))
                            })
                            .collect();
                        self.writeln(&format!(
                            "export type {}{} = {{ {} }}",
                            s.name,
                            gparams,
                            fields.join(", ")
                        ));
                    }
                }
                Item::Enum(e) => {
                    if let Some(einfo) = self.types.enums.get(&e.name) {
                        let gparams = if einfo.generics.is_empty() {
                            String::new()
                        } else {
                            format!("<{}>", einfo.generics.join(", "))
                        };
                        let variants: Vec<String> = einfo
                            .variants
                            .iter()
                            .map(|v| {
                                if v.fields.is_empty() {
                                    format!("{{ _tag: \"{}\" }}", v.name)
                                } else {
                                    let fs: Vec<String> = v
                                        .fields
                                        .iter()
                                        .map(|(fnm, fty)| {
                                            format!("{}: {}", escape_field(fnm), self.luau_type(fty))
                                        })
                                        .collect();
                                    format!("{{ _tag: \"{}\", {} }}", v.name, fs.join(", "))
                                }
                            })
                            .collect();
                        self.writeln(&format!(
                            "export type {}{} = {}",
                            e.name,
                            gparams,
                            variants.join(" | ")
                        ));
                    }
                }
                _ => {}
            }
        }
        if !self.body_buf.is_empty() {
            self.body_buf.push('\n');
        }
    }

    fn emit_constants(&mut self, program: &Program) {
        let mut any = false;
        for item in &program.items {
            if let Item::Const(c) = item {
                // Skip emitting inlined scalar constants at -O2 unless module exports them
                if self.opts.opt_level >= OptLevel::O2
                    && !self.opts.directives.is_module
                    && (self.opt.const_ints.contains_key(&c.name)
                        || self.opt.const_floats.contains_key(&c.name))
                {
                    continue;
                }
                let ty = self
                    .types
                    .consts
                    .get(&c.name)
                    .map(|t| self.luau_type(t))
                    .unwrap_or_else(|| "any".into());
                let val = self.emit_expr(&c.value);
                self.writeln(&format!("local {}: {} = {}", escape_ident(&c.name), ty, val));
                any = true;
            }
        }
        if any {
            self.body_buf.push('\n');
        }
    }

    pub(crate) fn emit_function(
        &mut self,
        f: &FnDecl,
        owner: Option<&str>,
        subst: &HashMap<String, Type>,
    ) {
        let Some(body) = &f.body else { return };

        let prev_subst = std::mem::replace(&mut self.current_subst, subst.clone());
        let prev_fn_key = std::mem::replace(
            &mut self.current_fn_key,
            match owner {
                Some(o) => format!("{}::{}", o, f.name),
                None => f.name.clone(),
            },
        );

        let fn_luau_name = match owner {
            Some(o) => format!("{}__{}", o, f.name),
            None => escape_ident(&f.name),
        };

        let sig = owner
            .and_then(|o| self.types.methods.get(&(o.to_string(), f.name.clone())))
            .or_else(|| self.types.functions.get(&f.name));

        let mut params_str = Vec::new();
        for (i, p) in f.params.iter().enumerate() {
            let pname = escape_ident(&p.name);
            let pty = if !subst.is_empty() {
                self.resolve_type_expr_simple(&p.ty, subst)
            } else {
                sig.and_then(|s| s.params.get(i))
                    .map(|(_, t, _)| t.substitute(subst))
                    .unwrap_or(Type::Unknown)
            };
            params_str.push(format!("{}: {}", pname, self.luau_type(&pty)));
        }

        let ret_ty = if !subst.is_empty() {
            f.ret_ty
                .as_ref()
                .map(|r| self.resolve_type_expr_simple(r, subst))
                .unwrap_or(Type::Unit)
        } else {
            let raw = sig.map(|s| s.ret.substitute(subst)).unwrap_or(Type::Unit);
            match raw {
                Type::Future(inner) => *inner,
                other => other,
            }
        };
        let ret_ann = if matches!(ret_ty, Type::Unit | Type::Never) {
            String::new()
        } else {
            format!(": {}", self.luau_type(&ret_ty))
        };

        self.writeln(&format!(
            "local function {}({}){}",
            fn_luau_name,
            params_str.join(", "),
            ret_ann
        ));
        self.indent += 1;
        self.drop_scopes.push(Vec::new());

        for stmt in &body.stmts {
            self.emit_stmt(stmt);
        }

        if let Some(tail) = &body.tail {
            if matches!(ret_ty, Type::Unit | Type::Never) {
                self.emit_expr_as_stmt(tail);
                self.emit_drops_for_top_scope();
            } else {
                let res = self.emit_expr(tail);
                if self.has_any_drops() {
                    let tmp = self.fresh_tmp("ret");
                    self.writeln(&format!("local {} = {}", tmp, res));
                    self.emit_all_drops();
                    self.writeln(&format!("return {}", tmp));
                } else {
                    self.writeln(&format!("return {}", res));
                }
            }
        } else {
            self.emit_drops_for_top_scope();
        }

        self.drop_scopes.pop();
        self.indent -= 1;
        self.writeln("end\n");

        self.current_subst = prev_subst;
        self.current_fn_key = prev_fn_key;
    }

    // ==================== RAII DROP HELPERS ====================

    pub(crate) fn register_drop_if_needed(&mut self, var_name: &str, ty: &Type) {
        let owner = type_owner_name(ty);
        if self.types.drop_types.contains(&owner) {
            let was_moved = self
                .opt
                .moved_vars_per_fn
                .get(&self.current_fn_key)
                .map_or(false, |s| s.contains(var_name));
            if !was_moved {
                if let Some(scope) = self.drop_scopes.last_mut() {
                    scope.push((escape_ident(var_name), owner));
                }
            }
        }
    }

    pub(crate) fn has_any_drops(&self) -> bool {
        self.drop_scopes.iter().any(|s| !s.is_empty())
    }

    pub(crate) fn emit_drops_for_top_scope(&mut self) {
        if let Some(scope) = self.drop_scopes.last().cloned() {
            if !scope.is_empty() && self.opts.annotate && !self.opts.minify {
                self.writeln("-- [rsluau] RAII Drop cleanup (LIFO)");
            }
            for (var, owner) in scope.into_iter().rev() {
                self.writeln(&format!("{}__drop({})", owner, var));
            }
        }
    }

    pub(crate) fn emit_all_drops(&mut self) {
        let scopes = self.drop_scopes.clone();
        for scope in scopes.into_iter().rev() {
            for (var, owner) in scope.into_iter().rev() {
                self.writeln(&format!("{}__drop({})", owner, var));
            }
        }
    }

    // ==================== SHARED UTILITIES ====================

    pub(crate) fn expr_type(&self, expr: &Expr) -> Option<Type> {
        self.expr_type_span(expr.span)
    }

    pub(crate) fn expr_type_span(&self, span: Span) -> Option<Type> {
        self.types
            .expr_types
            .get(&span)
            .map(|t| t.substitute(&self.current_subst))
    }

    pub(crate) fn luau_type(&self, ty: &Type) -> String {
        ty.substitute(&self.current_subst)
            .to_luau_type(&self.types.packed_layouts)
    }

    pub(crate) fn element_stride(&self, elem: &Type) -> usize {
        if let Some(prim) = PackedPrim::from_type(elem) {
            return prim.size_align().0;
        }
        if let Type::Struct(sname, _) = elem {
            if let Some(layout) = self.types.packed_layouts.get(sname) {
                return layout.stride;
            }
        }
        4
    }

    pub(crate) fn lookup_packed_field(
        &self,
        obj: &Expr,
        field: &str,
    ) -> Option<(PackedLayout, PackedField)> {
        if let Some(Type::Struct(sname, _)) = self.expr_type(obj).map(|t| t.deref_all().clone()) {
            if let Some(layout) = self.types.packed_layouts.get(&sname) {
                if let Some(pf) = layout.field(field) {
                    return Some((layout.clone(), pf.clone()));
                }
            }
        }
        None
    }

    pub(crate) fn lookup_bufvec_packed_field(
        &self,
        bv_expr: &Expr,
        field: &str,
    ) -> Option<(PackedLayout, PackedField)> {
        if let Some(Type::BufferVec(elem)) = self.expr_type(bv_expr).map(|t| t.deref_all().clone())
        {
            if let Type::Struct(sname, _) = elem.as_ref() {
                if let Some(layout) = self.types.packed_layouts.get(sname) {
                    if let Some(pf) = layout.field(field) {
                        return Some((layout.clone(), pf.clone()));
                    }
                }
            }
        }
        None
    }

    pub(crate) fn find_active_hoist(
        &self,
        bv_expr: &Expr,
        index_expr: &Expr,
    ) -> Option<&LoopBufferHoist> {
        let ExprKind::Ident(bv_name) = &bv_expr.kind else {
            return None;
        };
        let ExprKind::Ident(idx_name) = &index_expr.kind else {
            return None;
        };
        self.active_hoists
            .iter()
            .rev()
            .find(|h| h.bv_name == *bv_name && h.index_var == *idx_name)
    }

    pub(crate) fn resolve_type_expr_simple(
        &self,
        ty: &TypeExpr,
        subst: &HashMap<String, Type>,
    ) -> Type {
        match ty {
            TypeExpr::Unit(_) => Type::Unit,
            TypeExpr::Ref { is_mut, inner, .. } => Type::Ref {
                is_mut: *is_mut,
                inner: Box::new(self.resolve_type_expr_simple(inner, subst)),
            },
            TypeExpr::Path { segments, args, .. } => {
                let name = segments.last().map(|s| s.as_str()).unwrap_or("");
                if let Some(c) = subst.get(name) {
                    return c.clone();
                }
                let rargs: Vec<Type> = args
                    .iter()
                    .map(|a| self.resolve_type_expr_simple(a, subst))
                    .collect();
                match name {
                    "i8" => Type::I8,
                    "i16" => Type::I16,
                    "i32" => Type::I32,
                    "i64" => Type::I64,
                    "isize" => Type::ISize,
                    "u8" => Type::U8,
                    "u16" => Type::U16,
                    "u32" => Type::U32,
                    "u64" => Type::U64,
                    "usize" => Type::USize,
                    "f32" => Type::F32,
                    "f64" => Type::F64,
                    "bool" => Type::Bool,
                    "String" | "str" => Type::Str,
                    "Vec" => Type::Vec(Box::new(rargs.into_iter().next().unwrap_or(Type::Unknown))),
                    "BufferVec" => {
                        Type::BufferVec(Box::new(rargs.into_iter().next().unwrap_or(Type::Unknown)))
                    }
                    "Option" => {
                        Type::Option(Box::new(rargs.into_iter().next().unwrap_or(Type::Unknown)))
                    }
                    "Result" => Type::Result(
                        Box::new(rargs.first().cloned().unwrap_or(Type::Unknown)),
                        Box::new(rargs.get(1).cloned().unwrap_or(Type::Unknown)),
                    ),
                    other => {
                        if self.types.structs.contains_key(other) {
                            Type::Struct(other.to_string(), rargs)
                        } else if self.types.enums.contains_key(other) {
                            Type::Enum(other.to_string(), rargs)
                        } else {
                            Type::Unknown
                        }
                    }
                }
            }
            _ => Type::Unknown,
        }
    }

    pub(crate) fn emit_temp_decl(&mut self, name: &str, luau_ty: Option<&str>) {
        match luau_ty {
            Some(t) if t != "()" && t != "any" => self.writeln(&format!("local {}: {}", name, t)),
            _ => self.writeln(&format!("local {}", name)),
        }
    }

    pub(crate) fn fresh_tmp(&mut self, prefix: &str) -> String {
        self.tmp_counter += 1;
        format!("_{}_{}", prefix, self.tmp_counter)
    }

    pub(crate) fn writeln(&mut self, line: &str) {
        for _ in 0..self.indent {
            self.body_buf.push('\t');
        }
        self.body_buf.push_str(line);
        self.body_buf.push('\n');
    }
}

pub(crate) fn is_simple_inline_expr(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Int(_, _)
            | ExprKind::Float(_, _)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Ident(_)
            | ExprKind::Path(_, _)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Cast { .. }
            | ExprKind::Field { .. }
            | ExprKind::TupleIndex { .. }
            | ExprKind::Index { .. }
            | ExprKind::Ref { .. }
            | ExprKind::Deref(_)
    )
}

pub(crate) fn is_atomic_expr(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::Int(_, _)
            | ExprKind::Float(_, _)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Ident(_)
            | ExprKind::Path(_, _)
            | ExprKind::Field { .. }
            | ExprKind::TupleIndex { .. }
            | ExprKind::Index { .. }
            | ExprKind::Call { .. }
            | ExprKind::MethodCall { .. }
    )
}

pub(crate) fn format_byte_offset(idx_expr: &Expr, idx_s: &str, stride: usize, field_offset: usize) -> String {
    if let ExprKind::Int(n, _) = idx_expr.kind {
        return format!("{}", i128::from(n) * stride as i128 + field_offset as i128);
    }
    let scaled = if stride == 1 {
        idx_s.to_string()
    } else if is_atomic_expr(idx_expr) {
        format!("{} * {}", idx_s, stride)
    } else {
        format!("({}) * {}", idx_s, stride)
    };
    if field_offset == 0 {
        scaled
    } else {
        format!("{} + {}", scaled, field_offset)
    }
}

pub(crate) fn format_hoisted_offset(off_local: &str, field_offset: usize) -> String {
    if field_offset == 0 {
        off_local.to_string()
    } else {
        format!("{} + {}", off_local, field_offset)
    }
}

pub(crate) fn format_minus_one(end_expr: &Expr, end_s: &str) -> String {
    if let ExprKind::Int(n, _) = end_expr.kind {
        return format!("{}", i128::from(n) - 1);
    }
    if is_atomic_expr(end_expr) {
        format!("{} - 1", end_s)
    } else {
        format!("({}) - 1", end_s)
    }
}

pub(crate) fn escape_ident(name: &str) -> String {
    match name {
        "and" | "do" | "elseif" | "end" | "function" | "local" | "nil" | "not" | "or"
        | "repeat" | "then" | "until" => format!("_{}", name),
        other => other.to_string(),
    }
}

pub(crate) fn escape_field(name: &str) -> String {
    escape_ident(name)
}

pub(crate) fn restore_rename(map: &mut HashMap<String, String>, key: &str, prev: Option<String>) {
    if let Some(p) = prev {
        map.insert(key.to_string(), p);
    } else {
        map.remove(key);
    }
}

pub(crate) fn quote_luau_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\000"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Compact output mode (`--minify`): keeps `--!` directives, strips non-directive comments & blank lines.
fn minify_luau(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for line in code.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("--") && !trimmed.starts_with("--!") {
            continue;
        }
        out.push_str(trimmed);
        out.push('\n');
    }
    out
}
