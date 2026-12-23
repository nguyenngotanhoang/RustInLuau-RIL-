use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::expand::{collect_derives, get_luau_global_attr, has_attr, ScriptKind};
use crate::span::Span;
use crate::types::*;

#[derive(Debug, Clone)]
struct VarBinding {
    ty: Type,
    is_mut: bool,
    span: Span,
}

pub struct TypeChecker<'a> {
    pub table: TypeTable,
    diags: &'a mut Diagnostics,
    scopes: Vec<HashMap<String, VarBinding>>,
    current_ret: Option<Type>,
    current_self: Option<Type>,
    in_async_fn: bool,
    script_kind: ScriptKind,
    current_generics: HashMap<String, Vec<String>>,
    trait_default_bodies: HashMap<(String, String), FnDecl>,
}

impl<'a> TypeChecker<'a> {
    pub fn new(diags: &'a mut Diagnostics) -> Self {
        Self {
            table: TypeTable::default(),
            diags,
            scopes: Vec::new(),
            current_ret: None,
            current_self: None,
            in_async_fn: false,
            script_kind: ScriptKind::Default,
            current_generics: HashMap::new(),
            trait_default_bodies: HashMap::new(),
        }
    }

    pub(crate) fn with_script_kind(mut self, kind: ScriptKind) -> Self {
        self.script_kind = kind;
        self
    }

    fn check_roblox_side(&mut self, owner: &str, member: &str, span: Span) {
        let required = match (self.script_kind, owner, member) {
            (ScriptKind::Server, "RemoteEvent", "FireServer" | "OnClientEvent")
            | (ScriptKind::Server, "Players", "LocalPlayer") => "client",
            (ScriptKind::Client, "RemoteEvent", "FireClient" | "FireAllClients" | "OnServerEvent")
            | (ScriptKind::Client, "DataStoreService", "GetDataStore")
            | (ScriptKind::Client, "DataStore", "GetAsync" | "SetAsync" | "RemoveAsync") => "server",
            _ => return,
        };
        self.diags.push(
            Diagnostic::error(
                "E0010",
                format!("{owner}.{member} requires a Roblox {required} script"),
                span,
            )
            .with_help(format!("move this operation to a #![{required}] script")),
        );
    }

    pub fn check_program(mut self, program: &mut Program) -> TypeTable {
        self.collect_declarations(program);
        self.inject_trait_defaults_and_verify(program);
        self.check_items(program);
        self.table
    }

    // ==================== PASS 1: DECLARATIONS ====================

    fn collect_declarations(&mut self, program: &Program) {
        // First pass: register type names & aliases
        for item in &program.items {
            match item {
                Item::Struct(s) => {
                    let derives = collect_derives(&s.attrs);
                    let is_packed = has_attr(&s.attrs, "packed");
                    if is_packed || derives.contains(&"Copy".to_string()) {
                        self.table.copy_types.insert(s.name.clone());
                    }
                    self.table.structs.insert(
                        s.name.clone(),
                        StructInfo {
                            name: s.name.clone(),
                            generics: s.generics.iter().map(|g| g.name.clone()).collect(),
                            is_tuple: matches!(s.kind, StructKind::Tuple(_)),
                            is_unit: matches!(s.kind, StructKind::Unit),
                            is_packed,
                            fields: Vec::new(),
                            span: s.span,
                        },
                    );
                }
                Item::Enum(e) => {
                    let derives = collect_derives(&e.attrs);
                    if derives.contains(&"Copy".to_string()) {
                        self.table.copy_types.insert(e.name.clone());
                    }
                    self.table.enums.insert(
                        e.name.clone(),
                        EnumInfo {
                            name: e.name.clone(),
                            generics: e.generics.iter().map(|g| g.name.clone()).collect(),
                            variants: Vec::new(),
                            span: e.span,
                        },
                    );
                }
                Item::ExternBlock(eb) => {
                    for ei in &eb.items {
                        if let ExternItem::Type { name, .. } = ei {
                            self.table.extern_types.entry(name.clone()).or_default();
                        }
                    }
                }
                _ => {}
            }
        }

        // Resolve type aliases
        for item in &program.items {
            if let Item::TypeAlias(ta) = item {
                let target = self.resolve_type_expr(&ta.target, &HashSet::new());
                self.table.type_aliases.insert(ta.name.clone(), target);
            }
        }

        // Resolve struct fields & packed layouts, enum variants, traits, functions, externs
        for item in &program.items {
            match item {
                Item::Struct(s) => {
                    let gset: HashSet<String> = s.generics.iter().map(|g| g.name.clone()).collect();
                    let fields = match &s.kind {
                        StructKind::Named(fs) => fs
                            .iter()
                            .map(|f| (f.name.clone(), self.resolve_type_expr(&f.ty, &gset)))
                            .collect(),
                        StructKind::Tuple(ts) => ts
                            .iter()
                            .enumerate()
                            .map(|(i, t)| (format!("_{}", i), self.resolve_type_expr(t, &gset)))
                            .collect(),
                        StructKind::Unit => Vec::new(),
                    };
                    let is_packed = has_attr(&s.attrs, "packed");
                    if is_packed {
                        self.build_packed_layout(&s.name, &fields, s.span);
                    }
                    if let Some(info) = self.table.structs.get_mut(&s.name) {
                        info.fields = fields;
                    }
                }
                Item::Enum(e) => {
                    let gset: HashSet<String> = e.generics.iter().map(|g| g.name.clone()).collect();
                    let mut variants = Vec::new();
                    for v in &e.variants {
                        let fields = match &v.kind {
                            VariantKind::Unit => Vec::new(),
                            VariantKind::Tuple(ts) => ts
                                .iter()
                                .enumerate()
                                .map(|(i, t)| (format!("_{}", i), self.resolve_type_expr(t, &gset)))
                                .collect(),
                            VariantKind::Struct(fs) => fs
                                .iter()
                                .map(|f| (f.name.clone(), self.resolve_type_expr(&f.ty, &gset)))
                                .collect(),
                        };
                        variants.push(EnumVariantInfo {
                            name: v.name.clone(),
                            kind_tag: VariantShape::from(&v.kind),
                            fields,
                        });
                    }
                    if let Some(info) = self.table.enums.get_mut(&e.name) {
                        info.variants = variants;
                    }
                }
                Item::Trait(t) => {
                    let mut methods = HashMap::new();
                    let mut required = HashSet::new();
                    let gset: HashSet<String> = t.generics.iter().map(|g| g.name.clone()).collect();
                    for m in &t.methods {
                        let sig = self.build_fn_sig(m, &gset, None);
                        if m.body.is_none() {
                            required.insert(m.name.clone());
                        } else {
                            self.trait_default_bodies
                                .insert((t.name.clone(), m.name.clone()), m.clone());
                        }
                        methods.insert(m.name.clone(), sig);
                    }
                    self.table.traits.insert(
                        t.name.clone(),
                        TraitInfo {
                            name: t.name.clone(),
                            methods,
                            required_methods: required,
                        },
                    );
                }
                Item::Fn(f) => {
                    let gset: HashSet<String> = f.generics.iter().map(|g| g.name.clone()).collect();
                    let sig = self.build_fn_sig(f, &gset, None);
                    self.table.functions.insert(f.name.clone(), sig);
                }
                Item::Const(c) => {
                    let ty = self.resolve_type_expr(&c.ty, &HashSet::new());
                    self.table.consts.insert(c.name.clone(), ty);
                }
                Item::ExternBlock(eb) => {
                    for ei in &eb.items {
                        match ei {
                            ExternItem::Fn(ef) => {
                                let params = ef
                                    .params
                                    .iter()
                                    .map(|p| {
                                        (
                                            p.name.clone(),
                                            self.resolve_type_expr(&p.ty, &HashSet::new()),
                                            p.self_kind,
                                        )
                                    })
                                    .collect();
                                let ret = ef
                                    .ret_ty
                                    .as_ref()
                                    .map(|t| self.resolve_type_expr(t, &HashSet::new()))
                                    .unwrap_or(Type::Unit);
                                let global = get_luau_global_attr(&ef.attrs)
                                    .unwrap_or_else(|| ef.name.clone());
                                self.table.functions.insert(
                                    ef.name.clone(),
                                    FnSig {
                                        name: ef.name.clone(),
                                        generics: Vec::new(),
                                        params,
                                        ret,
                                        is_async: false,
                                        is_extern: true,
                                        luau_global: Some(global),
                                    },
                                );
                            }
                            ExternItem::Type { name, methods, .. } => {
                                let mut map = HashMap::new();
                                for m in methods {
                                    let params = m
                                        .params
                                        .iter()
                                        .map(|p| {
                                            let ty = if p.is_self {
                                                Type::Extern(name.clone())
                                            } else {
                                                self.resolve_type_expr(&p.ty, &HashSet::new())
                                            };
                                            (p.name.clone(), ty, p.self_kind)
                                        })
                                        .collect();
                                    let ret = m
                                        .ret_ty
                                        .as_ref()
                                        .map(|t| self.resolve_type_expr(t, &HashSet::new()))
                                        .unwrap_or(Type::Unit);
                                    map.insert(
                                        m.name.clone(),
                                        FnSig {
                                            name: m.name.clone(),
                                            generics: Vec::new(),
                                            params,
                                            ret,
                                            is_async: false,
                                            is_extern: true,
                                            luau_global: get_luau_global_attr(&m.attrs),
                                        },
                                    );
                                }
                                self.table.extern_types.insert(name.clone(), map);
                            }
                            ExternItem::Static { attrs, name, ty, .. } => {
                                let resolved = self.resolve_type_expr(ty, &HashSet::new());
                                let global =
                                    get_luau_global_attr(attrs).unwrap_or_else(|| name.clone());
                                self.table
                                    .extern_statics
                                    .insert(name.clone(), (resolved, global));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn inject_trait_defaults_and_verify(&mut self, program: &mut Program) {
        let mut refresher = SpanRefresher::new(500_000);
        for item in &mut program.items {
            if let Item::Impl(imp) = item {
                let gset: HashSet<String> = imp.generics.iter().map(|g| g.name.clone()).collect();
                let target_ty = self.resolve_type_expr(&imp.target_ty, &gset);
                let owner_name = type_owner_name(&target_ty);

                if let Some(trait_name) = &imp.trait_name {
                    if trait_name == "Drop" {
                        self.table.drop_types.insert(owner_name.clone());
                    }
                    let implemented: HashSet<String> =
                        imp.methods.iter().map(|m| m.name.clone()).collect();

                    if let Some(trait_info) = self.table.traits.get(trait_name).cloned() {
                        for req in &trait_info.required_methods {
                            if !implemented.contains(req) {
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0007",
                                        format!(
                                            "not all trait items implemented for `{}`: missing `{}`",
                                            trait_name, req
                                        ),
                                        imp.span,
                                    )
                                    .with_help(format!("implement `fn {}(...)` in `impl {} for {}`", req, trait_name, owner_name)),
                                );
                            }
                        }
                        // Inject default trait methods not overridden (with fresh unique spans!)
                        for mname in trait_info.methods.keys() {
                            if !implemented.contains(mname) {
                                if let Some(default_fn) =
                                    self.trait_default_bodies.get(&(trait_name.clone(), mname.clone()))
                                {
                                    let mut cloned = default_fn.clone();
                                    refresher.refresh_fn(&mut cloned);
                                    imp.methods.push(cloned);
                                }
                            }
                        }
                    }

                    let method_names: Vec<String> =
                        imp.methods.iter().map(|m| m.name.clone()).collect();
                    self.table
                        .trait_impls
                        .insert((owner_name.clone(), trait_name.clone()), method_names);
                }

                for m in &imp.methods {
                    let mut mg = gset.clone();
                    for g in &m.generics {
                        mg.insert(g.name.clone());
                    }
                    let sig = self.build_fn_sig(m, &mg, Some(&target_ty));
                    self.table
                        .methods
                        .insert((owner_name.clone(), m.name.clone()), sig);
                }
            }
        }
    }

    fn build_packed_layout(&mut self, name: &str, fields: &[(String, Type)], span: Span) {
        let mut offset = 0usize;
        let mut max_align = 1usize;
        let mut packed_fields = Vec::new();
        for (fname, fty) in fields {
            if let Some(prim) = PackedPrim::from_type(fty) {
                let (sz, align) = prim.size_align();
                max_align = max_align.max(align);
                let rem = offset % align;
                if rem != 0 {
                    offset += align - rem;
                }
                packed_fields.push(PackedField {
                    name: fname.clone(),
                    offset,
                    prim,
                });
                offset += sz;
            } else {
                self.diags.push(
                    Diagnostic::error(
                        "E0008",
                        format!(
                            "`#[packed]` struct `{}` field `{}` has unsupported type `{}`",
                            name, fname, fty
                        ),
                        span,
                    )
                    .with_help("`#[packed]` structs map directly to Luau `buffer` memory and only allow primitive numeric/bool fields (`u8`, `i8`, `u16`, `i16`, `u32`, `i32`, `f32`, `f64`, `bool`)"),
                );
            }
        }
        let rem = offset % max_align;
        let stride = if rem != 0 {
            offset + (max_align - rem)
        } else {
            offset.max(1)
        };
        self.table.packed_layouts.insert(
            name.to_string(),
            PackedLayout {
                fields: packed_fields,
                stride,
                align: max_align,
            },
        );
    }

    fn build_fn_sig(&self, f: &FnDecl, gset: &HashSet<String>, self_ty: Option<&Type>) -> FnSig {
        let mut params = Vec::new();
        for p in &f.params {
            let ty = if p.is_self {
                let base = self_ty.cloned().unwrap_or(Type::Unknown);
                match p.self_kind {
                    Some(SelfKind::Ref) => Type::Ref {
                        is_mut: false,
                        inner: Box::new(base),
                    },
                    Some(SelfKind::RefMut) => Type::Ref {
                        is_mut: true,
                        inner: Box::new(base),
                    },
                    _ => base,
                }
            } else {
                self.resolve_type_expr_with_self(&p.ty, gset, self_ty)
            };
            params.push((p.name.clone(), ty, p.self_kind));
        }
        let raw_ret = f
            .ret_ty
            .as_ref()
            .map(|t| self.resolve_type_expr_with_self(t, gset, self_ty))
            .unwrap_or(Type::Unit);
        let ret = if f.is_async {
            Type::Future(Box::new(raw_ret))
        } else {
            raw_ret
        };
        let generics = f
            .generics
            .iter()
            .map(|g| (g.name.clone(), g.bounds.clone()))
            .collect();
        FnSig {
            name: f.name.clone(),
            generics,
            params,
            ret,
            is_async: f.is_async,
            is_extern: false,
            luau_global: None,
        }
    }

    fn resolve_type_expr(&self, ty: &TypeExpr, generics: &HashSet<String>) -> Type {
        self.resolve_type_expr_with_self(ty, generics, self.current_self.as_ref())
    }

    fn resolve_type_expr_with_self(
        &self,
        ty: &TypeExpr,
        generics: &HashSet<String>,
        self_ty: Option<&Type>,
    ) -> Type {
        match ty {
            TypeExpr::Unit(_) => Type::Unit,
            TypeExpr::Infer(_) => Type::Unknown,
            TypeExpr::SelfType(_) => self_ty.cloned().unwrap_or(Type::Unknown),
            TypeExpr::Ref { is_mut, inner, .. } => Type::Ref {
                is_mut: *is_mut,
                inner: Box::new(self.resolve_type_expr_with_self(inner, generics, self_ty)),
            },
            TypeExpr::Tuple(ts, _) => Type::Tuple(
                ts.iter()
                    .map(|t| self.resolve_type_expr_with_self(t, generics, self_ty))
                    .collect(),
            ),
            TypeExpr::Array { elem, len, .. } => Type::Array(
                Box::new(self.resolve_type_expr_with_self(elem, generics, self_ty)),
                *len,
            ),
            TypeExpr::Fn { params, ret, .. } => Type::Fn {
                params: params
                    .iter()
                    .map(|p| self.resolve_type_expr_with_self(p, generics, self_ty))
                    .collect(),
                ret: Box::new(self.resolve_type_expr_with_self(ret, generics, self_ty)),
            },
            TypeExpr::Path { segments, args, .. } => {
                let name = segments.last().map(|s| s.as_str()).unwrap_or("");
                let rargs: Vec<Type> = args
                    .iter()
                    .map(|a| self.resolve_type_expr_with_self(a, generics, self_ty))
                    .collect();

                if generics.contains(name) {
                    return Type::Generic(name.to_string());
                }
                if let Some(aliased) = self.table.type_aliases.get(name) {
                    return aliased.clone();
                }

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
                    "char" => Type::Char,
                    "str" | "String" => Type::Str,
                    "Vec" => Type::Vec(Box::new(rargs.into_iter().next().unwrap_or(Type::Unknown))),
                    "BufferVec" => {
                        Type::BufferVec(Box::new(rargs.into_iter().next().unwrap_or(Type::Unknown)))
                    }
                    "HashMap" => {
                        let k = rargs.first().cloned().unwrap_or(Type::Unknown);
                        let v = rargs.get(1).cloned().unwrap_or(Type::Unknown);
                        Type::HashMap(Box::new(k), Box::new(v))
                    }
                    "Option" => {
                        Type::Option(Box::new(rargs.into_iter().next().unwrap_or(Type::Unknown)))
                    }
                    "Result" => {
                        let o = rargs.first().cloned().unwrap_or(Type::Unknown);
                        let e = rargs.get(1).cloned().unwrap_or(Type::Unknown);
                        Type::Result(Box::new(o), Box::new(e))
                    }
                    "Self" => self_ty.cloned().unwrap_or(Type::Unknown),
                    _ => {
                        if self.table.structs.contains_key(name) {
                            Type::Struct(name.to_string(), rargs)
                        } else if self.table.enums.contains_key(name) {
                            Type::Enum(name.to_string(), rargs)
                        } else if self.table.extern_types.contains_key(name) {
                            Type::Extern(name.to_string())
                        } else {
                            Type::Unknown
                        }
                    }
                }
            }
        }
    }

    // ==================== PASS 2: CHECKING BODIES ====================

    fn check_items(&mut self, program: &Program) {
        for item in &program.items {
            match item {
                Item::Const(c) => {
                    let expected = self.resolve_type_expr(&c.ty, &HashSet::new());
                    let actual = self.check_expr(&c.value, Some(&expected));
                    self.expect_compatible(&expected, &actual, c.value.span);
                }
                Item::Fn(f) => {
                    self.check_fn(f, None, &[]);
                }
                Item::Impl(imp) => {
                    let gset: HashSet<String> = imp.generics.iter().map(|g| g.name.clone()).collect();
                    let target_ty = self.resolve_type_expr(&imp.target_ty, &gset);
                    for m in &imp.methods {
                        self.check_fn(m, Some(target_ty.clone()), &imp.generics);
                    }
                }
                _ => {}
            }
        }
    }

    fn check_fn(&mut self, f: &FnDecl, self_ty: Option<Type>, impl_generics: &[GenericParam]) {
        let Some(body) = &f.body else { return };
        let prev_self = self.current_self.replace(self_ty.clone().unwrap_or(Type::Unknown));
        let prev_generics = std::mem::take(&mut self.current_generics);
        let mut gset = HashSet::new();
        for g in impl_generics.iter().chain(f.generics.iter()) {
            gset.insert(g.name.clone());
            self.current_generics.insert(g.name.clone(), g.bounds.clone());
        }

        let ret_ty = f
            .ret_ty
            .as_ref()
            .map(|t| self.resolve_type_expr_with_self(t, &gset, self_ty.as_ref()))
            .unwrap_or(Type::Unit);
        let prev_ret = self.current_ret.replace(ret_ty.clone());
        let prev_async = self.in_async_fn;
        self.in_async_fn = f.is_async;

        self.push_scope();
        for p in &f.params {
            let pty = if p.is_self {
                let base = self_ty.clone().unwrap_or(Type::Unknown);
                match p.self_kind {
                    Some(SelfKind::Ref) => Type::Ref {
                        is_mut: false,
                        inner: Box::new(base),
                    },
                    Some(SelfKind::RefMut) => Type::Ref {
                        is_mut: true,
                        inner: Box::new(base),
                    },
                    _ => base,
                }
            } else {
                self.resolve_type_expr_with_self(&p.ty, &gset, self_ty.as_ref())
            };
            let is_mut = p.is_mut || matches!(p.self_kind, Some(SelfKind::RefMut));
            self.define_var(p.name.clone(), pty, is_mut, p.span);
        }

        let body_ty = self.check_block(body, Some(&ret_ty));
        if ret_ty != Type::Unit && body_ty != Type::Never {
            self.expect_compatible(&ret_ty, &body_ty, body.span);
        }

        self.pop_scope();
        self.current_ret = prev_ret;
        self.in_async_fn = prev_async;
        self.current_self = prev_self;
        self.current_generics = prev_generics;
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn define_var(&mut self, name: String, ty: Type, is_mut: bool, span: Span) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, VarBinding { ty, is_mut, span });
        }
    }

    fn lookup_var(&self, name: &str) -> Option<&VarBinding> {
        for scope in self.scopes.iter().rev() {
            if let Some(b) = scope.get(name) {
                return Some(b);
            }
        }
        None
    }

    fn check_block(&mut self, block: &Block, expected: Option<&Type>) -> Type {
        self.push_scope();
        let mut diverged = false;
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let { pat, ty, init, .. } => {
                    let gset: HashSet<String> = self.current_generics.keys().cloned().collect();
                    let ann = ty.as_ref().map(|t| self.resolve_type_expr(t, &gset));
                    let init_ty = if let Some(expr) = init {
                        let actual = self.check_expr(expr, ann.as_ref());
                        if matches!(actual, Type::Iterator(_))
                            && matches!(&expr.kind, ExprKind::MethodCall { method, .. }
                                if matches!(method.as_str(), "step_by" | "filter" | "map" | "skip" | "take" | "enumerate"))
                        {
                            self.diags.push(
                                Diagnostic::error(
                                    "E0002",
                                    "iterator adapters cannot be stored directly",
                                    expr.span,
                                )
                                .with_help("consume the chain in a for loop or call .collect() to store its values"),
                            );
                        }
                        if let Some(a) = &ann {
                            self.expect_compatible(a, &actual, expr.span);
                            a.clone()
                        } else {
                            actual.concrete_default()
                        }
                    } else {
                        ann.unwrap_or(Type::Unknown)
                    };
                    self.bind_pattern(pat, &init_ty);
                }
                Stmt::Expr(e) | Stmt::ExprNoSemi(e) => {
                    let t = self.check_expr(e, None);
                    if t == Type::Never {
                        diverged = true;
                    }
                }
                Stmt::Item(item) => {
                    if let Item::Fn(f) = item.as_ref() {
                        let gset: HashSet<String> = f.generics.iter().map(|g| g.name.clone()).collect();
                        let sig = self.build_fn_sig(f, &gset, None);
                        self.table.functions.insert(f.name.clone(), sig);
                        self.check_fn(f, None, &[]);
                    }
                }
            }
        }

        let res = if let Some(tail) = &block.tail {
            self.check_expr(tail, expected)
        } else if diverged {
            Type::Never
        } else {
            Type::Unit
        };

        self.pop_scope();
        self.table.expr_types.insert(block.span, res.clone());
        res
    }

    fn bind_pattern(&mut self, pat: &Pattern, ty: &Type) {
        let base_ty = ty.deref_all();
        match &pat.kind {
            PatternKind::Wildcard => {}
            PatternKind::Ident { is_mut, name } => {
                self.define_var(name.clone(), ty.clone(), *is_mut, pat.span);
            }
            PatternKind::Tuple(elems) => {
                if let Type::Tuple(tys) = base_ty {
                    for (p, t) in elems.iter().zip(tys.iter()) {
                        self.bind_pattern(p, t);
                    }
                } else {
                    for p in elems {
                        self.bind_pattern(p, &Type::Unknown);
                    }
                }
            }
            PatternKind::TupleStruct { path, elems } => {
                let first = path.first().map(|s| s.as_str()).unwrap_or("");
                let last = path.last().map(|s| s.as_str()).unwrap_or("");
                if last == "Some" {
                    let inner = match base_ty {
                        Type::Option(i) => i.as_ref().clone(),
                        _ => Type::Unknown,
                    };
                    if let Some(p) = elems.first() {
                        self.bind_pattern(p, &inner);
                    }
                    return;
                }
                if last == "Ok" {
                    let inner = match base_ty {
                        Type::Result(o, _) => o.as_ref().clone(),
                        _ => Type::Unknown,
                    };
                    if let Some(p) = elems.first() {
                        self.bind_pattern(p, &inner);
                    }
                    return;
                }
                if last == "Err" {
                    let inner = match base_ty {
                        Type::Result(_, e) => e.as_ref().clone(),
                        _ => Type::Unknown,
                    };
                    if let Some(p) = elems.first() {
                        self.bind_pattern(p, &inner);
                    }
                    return;
                }

                // Enum tuple variant
                if let Type::Enum(ename, eargs) = base_ty {
                    if let Some(einfo) = self.table.enums.get(ename).cloned() {
                        let sub = build_generic_map(&einfo.generics, eargs);
                        if let Some(v) = einfo.variants.iter().find(|v| v.name == last) {
                            for (p, (_, ft)) in elems.iter().zip(v.fields.iter()) {
                                self.bind_pattern(p, &ft.substitute(&sub));
                            }
                            return;
                        }
                    }
                }
                // Tuple struct
                if let Some(sinfo) = self.table.structs.get(first).cloned() {
                    for (p, (_, ft)) in elems.iter().zip(sinfo.fields.iter()) {
                        self.bind_pattern(p, ft);
                    }
                    return;
                }
                for p in elems {
                    self.bind_pattern(p, &Type::Unknown);
                }
            }
            PatternKind::Struct { path, fields, .. } => {
                let last = path.last().map(|s| s.as_str()).unwrap_or("");
                if let Type::Enum(ename, eargs) = base_ty {
                    if let Some(einfo) = self.table.enums.get(ename).cloned() {
                        let sub = build_generic_map(&einfo.generics, eargs);
                        if let Some(v) = einfo.variants.iter().find(|v| v.name == last) {
                            for (fname, fpat) in fields {
                                let ft = v
                                    .fields
                                    .iter()
                                    .find(|(n, _)| n == fname)
                                    .map(|(_, t)| t.substitute(&sub))
                                    .unwrap_or(Type::Unknown);
                                self.bind_pattern(fpat, &ft);
                            }
                            return;
                        }
                    }
                }
                if let Type::Struct(sname, sargs) = base_ty {
                    if let Some(sinfo) = self.table.structs.get(sname).cloned() {
                        let sub = build_generic_map(&sinfo.generics, sargs);
                        for (fname, fpat) in fields {
                            let ft = sinfo
                                .fields
                                .iter()
                                .find(|(n, _)| n == fname)
                                .map(|(_, t)| t.substitute(&sub))
                                .unwrap_or(Type::Unknown);
                            self.bind_pattern(fpat, &ft);
                        }
                        return;
                    }
                }
                for (_, fpat) in fields {
                    self.bind_pattern(fpat, &Type::Unknown);
                }
            }
            PatternKind::Or(alts) => {
                if let Some(first) = alts.first() {
                    self.bind_pattern(first, ty);
                }
            }
            _ => {}
        }
    }

    fn check_expr(&mut self, expr: &Expr, expected: Option<&Type>) -> Type {
        let ty = self.check_expr_inner(expr, expected);
        self.table.expr_types.insert(expr.span, ty.clone());
        ty
    }

    fn check_expr_inner(&mut self, expr: &Expr, expected: Option<&Type>) -> Type {
        match &expr.kind {
            ExprKind::Int(_, suf) => match suf.as_deref() {
                Some("i8") => Type::I8,
                Some("i16") => Type::I16,
                Some("i32") => Type::I32,
                Some("i64") => Type::I64,
                Some("isize") => Type::ISize,
                Some("u8") => Type::U8,
                Some("u16") => Type::U16,
                Some("u32") => Type::U32,
                Some("u64") => Type::U64,
                Some("usize") => Type::USize,
                _ => match expected {
                    Some(t) if t.is_int() => t.clone(),
                    _ => Type::IntVar,
                },
            },
            ExprKind::Float(_, suf) => match suf.as_deref() {
                Some("f32") => Type::F32,
                Some("f64") => Type::F64,
                _ => match expected {
                    Some(t) if t.is_float() => t.clone(),
                    _ => Type::FloatVar,
                },
            },
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(_) => Type::Str,
            ExprKind::Char(_) => Type::Char,
            ExprKind::Unit => Type::Unit,

            ExprKind::Ident(name) => {
                if name == "None" {
                    return match expected {
                        Some(Type::Option(inner)) => Type::Option(inner.clone()),
                        _ => Type::Option(Box::new(Type::Unknown)),
                    };
                }
                if let Some(b) = self.lookup_var(name) {
                    return b.ty.clone();
                }
                if let Some(cty) = self.table.consts.get(name) {
                    self.table.const_refs.insert(expr.span);
                    return cty.clone();
                }
                if let Some((sty, _)) = self.table.extern_statics.get(name) {
                    return sty.clone();
                }
                if let Some(sig) = self.table.functions.get(name) {
                    return Type::Fn {
                        params: sig.params.iter().map(|(_, t, _)| t.clone()).collect(),
                        ret: Box::new(sig.ret.clone()),
                    };
                }
                if let Some(sinfo) = self.table.structs.get(name) {
                    if sinfo.is_unit {
                        return Type::Struct(name.clone(), Vec::new());
                    }
                    if sinfo.is_tuple {
                        return Type::Fn {
                            params: sinfo.fields.iter().map(|(_, t)| t.clone()).collect(),
                            ret: Box::new(Type::Struct(name.clone(), Vec::new())),
                        };
                    }
                }
                if name == "Some" || name == "Ok" || name == "Err" || name == "pcall_result" {
                    return Type::Unknown;
                }
                self.diags.push(
                    Diagnostic::error("E0004", format!("cannot find value `{}` in this scope", name), expr.span)
                        .with_label("not found in this scope"),
                );
                Type::Error
            }

            ExprKind::Path(segments, turbofish) => {
                self.check_path_expr(segments, turbofish, expr.span, expected)
            }

            ExprKind::Unary { op, expr: inner } => {
                let t = self.check_expr(inner, expected);
                match op {
                    UnaryOp::Neg => {
                        if !t.is_numeric() && t != Type::Unknown && t != Type::Error {
                            self.diags.push(Diagnostic::error(
                                "E0002",
                                format!("cannot apply unary `-` to `{}`", t),
                                expr.span,
                            ));
                        }
                        t
                    }
                    UnaryOp::Not => {
                        if t == Type::Bool || t.is_int() || t == Type::Unknown || t == Type::Error {
                            t
                        } else {
                            self.diags.push(Diagnostic::error(
                                "E0002",
                                format!("cannot apply unary `!` to `{}`", t),
                                expr.span,
                            ));
                            Type::Error
                        }
                    }
                }
            }

            ExprKind::Binary { op, left, right } => {
                let lt = self.check_expr(left, None);
                let rt = self.check_expr(right, Some(&lt));
                match op {
                    BinOp::And | BinOp::Or => {
                        self.expect_compatible(&Type::Bool, &lt, left.span);
                        self.expect_compatible(&Type::Bool, &rt, right.span);
                        Type::Bool
                    }
                    BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                        self.expect_compatible(&lt, &rt, right.span);
                        Type::Bool
                    }
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                        // Allow Extern operator overloading (e.g. Vector3 + Vector3, Vector3 * f64)
                        if matches!(lt.deref_all(), Type::Extern(_)) {
                            return lt.deref_all().clone();
                        }
                        if matches!(rt.deref_all(), Type::Extern(_)) {
                            return rt.deref_all().clone();
                        }
                        // Allow String + String concatenation nicely or numeric arithmetic
                        if lt == Type::Str && *op == BinOp::Add {
                            return Type::Str;
                        }
                        self.unify_numeric(&lt, &rt, expr.span)
                    }
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                        self.unify_numeric(&lt, &rt, expr.span)
                    }
                }
            }

            ExprKind::Assign { target, value, .. } => {
                self.check_target_mutability(target);
                let tt = self.check_expr(target, None);
                let vt = self.check_expr(value, Some(&tt));
                self.expect_compatible(&tt, &vt, value.span);
                Type::Unit
            }

            ExprKind::Cast { expr: inner, ty } => {
                let _ = self.check_expr(inner, None);
                let gset: HashSet<String> = self.current_generics.keys().cloned().collect();
                self.resolve_type_expr(ty, &gset)
            }

            ExprKind::Ref { is_mut, expr: inner } => {
                if *is_mut {
                    self.check_target_mutability(inner);
                }
                let inner_ty = self.check_expr(inner, None);
                Type::Ref {
                    is_mut: *is_mut,
                    inner: Box::new(inner_ty),
                }
            }

            ExprKind::Deref(inner) => {
                let t = self.check_expr(inner, None);
                match t {
                    Type::Ref { inner, .. } => *inner,
                    other => other,
                }
            }

            ExprKind::Try(inner) => {
                let t = self.check_expr(inner, None);
                let ret_ty = self.current_ret.clone().unwrap_or(Type::Unit);
                match (&t, &ret_ty) {
                    (Type::Option(ok), Type::Option(_)) => ok.as_ref().clone(),
                    (Type::Result(ok, err), Type::Result(_, ret_err)) => {
                        self.expect_compatible(ret_err, err, expr.span);
                        ok.as_ref().clone()
                    }
                    (Type::Unknown | Type::Error, _) => Type::Unknown,
                    _ => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0006",
                                format!(
                                    "the `?` operator cannot be applied to `{}` in a function returning `{}`",
                                    t, ret_ty
                                ),
                                expr.span,
                            )
                            .with_help("`?` requires the function to return a matching `Option<...>` or `Result<..., E>`"),
                        );
                        Type::Error
                    }
                }
            }

            ExprKind::Await(inner) => {
                if !self.in_async_fn {
                    self.diags.push(
                        Diagnostic::error(
                            "E0009",
                            "`.await` is only allowed inside `async fn`",
                            expr.span,
                        )
                        .with_label("only allowed inside `async` functions")
                        .with_help("mark the enclosing function with `async fn`"),
                    );
                }
                let t = self.check_expr(inner, None);
                match t {
                    Type::Future(ok) | Type::TaskHandle(ok) => ok.as_ref().clone(),
                    Type::Unknown | Type::Error => Type::Unknown,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                "E0002",
                                format!("`{}` is not a `Future` or `TaskHandle` and cannot be awaited", other),
                                expr.span,
                            )
                            .with_help("call an `async fn` or `spawn!(...)` before using `.await`"),
                        );
                        Type::Error
                    }
                }
            }

            ExprKind::Call { callee, args } => self.check_call(callee, args, expr.span, expected),

            ExprKind::MethodCall {
                receiver,
                method,
                turbofish,
                args,
            } => self.check_method_call(receiver, method, turbofish, args, expr.span, expected),

            ExprKind::Field { expr: obj, field } => {
                let ot = self.check_expr(obj, None);
                let base = ot.deref_all();
                match base {
                    Type::Struct(sname, sargs) => {
                        if let Some(sinfo) = self.table.structs.get(sname).cloned() {
                            let sub = build_generic_map(&sinfo.generics, sargs);
                            if let Some((_, ft)) = sinfo.fields.iter().find(|(n, _)| n == field) {
                                return ft.substitute(&sub);
                            }
                            self.diags.push(Diagnostic::error(
                                "E0004",
                                format!("no field `{}` on struct `{}`", field, sname),
                                expr.span,
                            ));
                            Type::Error
                        } else {
                            Type::Unknown
                        }
                    }
                    Type::Extern(ename) => {
                        self.check_roblox_side(ename, field, expr.span);
                        // Typed Roblox API properties across Math, Instances, GUI, Players, Services, Events
                        match (ename.as_str(), field.as_str()) {
                            ("Vector2", "X" | "Y" | "Magnitude") => Type::F64,
                            ("Vector2", "Unit") => Type::Extern("Vector2".into()),
                            ("Vector3", "X" | "Y" | "Z" | "Magnitude") => Type::F64,
                            ("Vector3", "Unit") => Type::Extern("Vector3".into()),
                            ("CFrame", "Position" | "LookVector" | "RightVector" | "UpVector") => {
                                Type::Extern("Vector3".into())
                            }
                            ("CFrame", "X" | "Y" | "Z") => Type::F64,
                            ("Color3", "R" | "G" | "B") => Type::F64,
                            ("UDim", "Scale" | "Offset") => Type::F64,
                            ("UDim2", "X" | "Y") => Type::Extern("UDim".into()),
                            ("Instance" | "BasePart" | "GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame" | "ScreenGui", "Name" | "ClassName") => Type::Str,
                            ("Instance" | "BasePart" | "GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame" | "ScreenGui", "Parent") => {
                                Type::Option(Box::new(Type::Extern("Instance".into())))
                            }
                            ("BasePart", "Position" | "Size" | "Velocity" | "AssemblyLinearVelocity") => {
                                Type::Extern("Vector3".into())
                            }
                            ("BasePart", "CFrame") => Type::Extern("CFrame".into()),
                            ("BasePart", "Color") => Type::Extern("Color3".into()),
                            ("BasePart", "Transparency" | "Reflectance") => Type::F64,
                            ("BasePart", "Anchored" | "CanCollide") => Type::Bool,
                            ("BasePart", "Touched" | "TouchEnded") => Type::Extern("RBXScriptSignal".into()),
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "Visible" | "ClipsDescendants" | "Active") => Type::Bool,
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "Size" | "Position") => Type::Extern("UDim2".into()),
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "AbsoluteSize" | "AbsolutePosition" | "AnchorPoint") => Type::Extern("Vector2".into()),
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "BackgroundColor3" | "BorderColor3") => Type::Extern("Color3".into()),
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "BackgroundTransparency") => Type::F64,
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "LayoutOrder" | "ZIndex") => Type::I32,
                            ("GuiObject" | "Frame" | "TextLabel" | "TextButton" | "ScrollingFrame", "MouseEnter" | "MouseLeave") => Type::Extern("RBXScriptSignal".into()),
                            ("TextLabel" | "TextButton", "Text") => Type::Str,
                            ("TextLabel" | "TextButton", "TextColor3") => Type::Extern("Color3".into()),
                            ("TextLabel" | "TextButton", "TextTransparency" | "TextSize") => Type::F64,
                            ("TextLabel" | "TextButton", "TextScaled" | "TextWrapped") => Type::Bool,
                            ("TextButton", "MouseButton1Click" | "MouseButton2Click" | "Activated") => {
                                Type::Extern("RBXScriptSignal".into())
                            }
                            ("ScrollingFrame", "CanvasPosition") => Type::Extern("Vector2".into()),
                            ("ScrollingFrame", "CanvasSize") => Type::Extern("UDim2".into()),
                            ("ScreenGui", "Enabled" | "ResetOnSpawn") => Type::Bool,
                            ("ScreenGui", "DisplayOrder") => Type::I32,
                            ("Player", "Name" | "DisplayName") => Type::Str,
                            ("Player", "UserId") => Type::I64,
                            ("Player", "Character") => Type::Option(Box::new(Type::Extern("Instance".into()))),
                            ("Player", "CharacterAdded" | "CharacterRemoving") => Type::Extern("RBXScriptSignal".into()),
                            ("Players", "PlayerAdded" | "PlayerRemoving") => Type::Extern("RBXScriptSignal".into()),
                            ("Players", "LocalPlayer") => Type::Option(Box::new(Type::Extern("Player".into()))),
                            ("RunService", "Heartbeat" | "RenderStepped" | "Stepped") => Type::Extern("RBXScriptSignal".into()),
                            ("UserInputService", "InputBegan" | "InputEnded" | "InputChanged") => Type::Extern("RBXScriptSignal".into()),
                            ("RemoteEvent", "OnServerEvent" | "OnClientEvent") => Type::Extern("RBXScriptSignal".into()),
                            ("Tween", "Completed") => Type::Extern("RBXScriptSignal".into()),
                            ("RBXScriptConnection", "Connected") => Type::Bool,
                            _ => Type::Unknown,
                        }
                    }
                    Type::Unknown | Type::Error => Type::Unknown,
                    other => {
                        self.diags.push(Diagnostic::error(
                            "E0004",
                            format!("cannot access field `{}` on type `{}`", field, other),
                            expr.span,
                        ));
                        Type::Error
                    }
                }
            }

            ExprKind::TupleIndex { expr: obj, index } => {
                let ot = self.check_expr(obj, None);
                let base = ot.deref_all();
                match base {
                    Type::Tuple(ts) => ts.get(*index).cloned().unwrap_or(Type::Error),
                    Type::Struct(sname, sargs) => {
                        if let Some(sinfo) = self.table.structs.get(sname).cloned() {
                            let sub = build_generic_map(&sinfo.generics, sargs);
                            sinfo
                                .fields
                                .get(*index)
                                .map(|(_, t)| t.substitute(&sub))
                                .unwrap_or(Type::Error)
                        } else {
                            Type::Unknown
                        }
                    }
                    _ => Type::Unknown,
                }
            }

            ExprKind::Index { expr: obj, index } => {
                let ot = self.check_expr(obj, None);
                let it = self.check_expr(index, None);
                if matches!(ot.deref_all(), Type::BufferVec(_)) {
                    let negative = matches!(&index.kind,
                        ExprKind::Unary { op: UnaryOp::Neg, expr }
                            if matches!(expr.kind, ExprKind::Int(n, _) if n > 0));
                    if negative || !matches!(it, Type::Unknown | Type::Error | Type::Generic(_)) && !it.is_int() {
                        self.diags.push(Diagnostic::error(
                            "E0002",
                            "BufferVec index must be a non-negative integer",
                            index.span,
                        ));
                    }
                }
                match ot.deref_all() {
                    Type::Vec(e) | Type::Array(e, _) | Type::BufferVec(e) => e.as_ref().clone(),
                    Type::HashMap(_, v) => v.as_ref().clone(),
                    Type::Str => Type::Str,
                    _ => Type::Unknown,
                }
            }

            ExprKind::Tuple(elems) => {
                let expected_elems = match expected {
                    Some(Type::Tuple(ts)) => Some(ts.as_slice()),
                    _ => None,
                };
                let tys = elems
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        let exp = expected_elems.and_then(|ts| ts.get(i));
                        self.check_expr(e, exp).concrete_default()
                    })
                    .collect();
                Type::Tuple(tys)
            }

            ExprKind::Array(elems) => {
                let expected_elem = match expected {
                    Some(Type::Array(e, _)) | Some(Type::Vec(e)) => Some(e.as_ref()),
                    _ => None,
                };
                let mut elem_ty = expected_elem.cloned().unwrap_or(Type::Unknown);
                for e in elems {
                    let t = self.check_expr(e, expected_elem);
                    if elem_ty == Type::Unknown {
                        elem_ty = t.concrete_default();
                    }
                }
                Type::Array(Box::new(elem_ty), elems.len())
            }

            ExprKind::ArrayRepeat { value, count } => {
                let expected_elem = match expected {
                    Some(Type::Array(e, _)) | Some(Type::Vec(e)) => Some(e.as_ref()),
                    _ => None,
                };
                let vt = self.check_expr(value, expected_elem).concrete_default();
                let _ = self.check_expr(count, Some(&Type::USize));
                let len = match count.kind {
                    ExprKind::Int(n, _) => n.max(0) as usize,
                    _ => 0,
                };
                Type::Array(Box::new(vt), len)
            }

            ExprKind::StructLit { path, fields, rest } => {
                if let Some(r) = rest {
                    let _ = self.check_expr(r, expected);
                }
                // Enum struct variant: `Enum::Variant { ... }`
                if path.len() >= 2 {
                    let ename = &path[path.len() - 2];
                    let vname = &path[path.len() - 1];
                    if let Some(einfo) = self.table.enums.get(ename).cloned() {
                        let mut gmap: HashMap<String, Type> = HashMap::new();
                        if let Some(v) = einfo.variants.iter().find(|v| &v.name == vname) {
                            for (fname, fexpr) in fields {
                                let exp = v.fields.iter().find(|(n, _)| n == fname).map(|(_, t)| t);
                                let actual = self.check_expr(fexpr, exp);
                                if let Some(et) = exp {
                                    infer_generics(et, &actual.concrete_default(), &mut gmap);
                                }
                            }
                            let gargs = einfo
                                .generics
                                .iter()
                                .map(|g| gmap.get(g).cloned().unwrap_or(Type::Unknown))
                                .collect();
                            return Type::Enum(ename.clone(), gargs);
                        }
                    }
                }

                let sname = path.last().cloned().unwrap_or_default();
                let resolved_name = if sname == "Self" {
                    self.current_self
                        .as_ref()
                        .map(type_owner_name)
                        .unwrap_or(sname)
                } else {
                    sname
                };
                if let Some(sinfo) = self.table.structs.get(&resolved_name).cloned() {
                    let mut gmap: HashMap<String, Type> = HashMap::new();
                    if let Some(Type::Struct(_, eargs)) = expected {
                        for (g, a) in sinfo.generics.iter().zip(eargs.iter()) {
                            gmap.insert(g.clone(), a.clone());
                        }
                    }
                    let mut provided = HashSet::new();
                    for (fname, fexpr) in fields {
                        provided.insert(fname.clone());
                        if let Some((_, ft)) = sinfo.fields.iter().find(|(n, _)| n == fname) {
                            let expected_ft = ft.substitute(&gmap);
                            let actual = self.check_expr(fexpr, Some(&expected_ft));
                            infer_generics(ft, &actual.concrete_default(), &mut gmap);
                            let final_ft = ft.substitute(&gmap);
                            if !matches!(final_ft, Type::Generic(_)) {
                                self.expect_compatible(&final_ft, &actual, fexpr.span);
                            }
                        } else {
                            self.diags.push(Diagnostic::error(
                                "E0004",
                                format!("struct `{}` has no field `{}`", resolved_name, fname),
                                fexpr.span,
                            ));
                        }
                    }
                    if rest.is_none() {
                        for (fname, _) in &sinfo.fields {
                            if !provided.contains(fname) {
                                self.diags.push(Diagnostic::error(
                                    "E0004",
                                    format!("missing field `{}` in initializer of `{}`", fname, resolved_name),
                                    expr.span,
                                ));
                            }
                        }
                    }
                    let gargs = sinfo
                        .generics
                        .iter()
                        .map(|g| gmap.get(g).cloned().unwrap_or(Type::Unknown))
                        .collect();
                    Type::Struct(resolved_name, gargs)
                } else {
                    for (_, fexpr) in fields {
                        let _ = self.check_expr(fexpr, None);
                    }
                    self.diags.push(Diagnostic::error(
                        "E0004",
                        format!("unknown struct `{}`", resolved_name),
                        expr.span,
                    ));
                    Type::Error
                }
            }

            ExprKind::Range { start, end, .. } => {
                let st = start
                    .as_ref()
                    .map(|e| self.check_expr(e, None))
                    .unwrap_or(Type::I32);
                let et = end
                    .as_ref()
                    .map(|e| self.check_expr(e, Some(&st)))
                    .unwrap_or(st.clone());
                let elem = if st == Type::IntVar { et.concrete_default() } else { st.concrete_default() };
                Type::Range(Box::new(elem))
            }

            ExprKind::Block(block) => self.check_block(block, expected),

            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let ct = self.check_expr(cond, Some(&Type::Bool));
                self.expect_compatible(&Type::Bool, &ct, cond.span);
                let tt = self.check_block(then_branch, expected);
                if let Some(eb) = else_branch {
                    let et = self.check_expr(eb, Some(&tt));
                    if tt == Type::Never {
                        et
                    } else if et == Type::Never {
                        tt
                    } else {
                        self.expect_compatible(&tt, &et, eb.span);
                        tt
                    }
                } else {
                    Type::Unit
                }
            }

            ExprKind::IfLet {
                pat,
                expr: scrut,
                then_branch,
                else_branch,
            } => {
                let st = self.check_expr(scrut, None);
                self.push_scope();
                self.bind_pattern(pat, &st);
                let tt = self.check_block(then_branch, expected);
                self.pop_scope();
                if let Some(eb) = else_branch {
                    let et = self.check_expr(eb, Some(&tt));
                    if tt == Type::Never { et } else { tt }
                } else {
                    Type::Unit
                }
            }

            ExprKind::Match { scrutinee, arms } => {
                let st = self.check_expr(scrutinee, None);
                self.check_match_exhaustiveness(&st, arms, expr.span);
                let mut result_ty: Option<Type> = None;
                for arm in arms {
                    self.push_scope();
                    self.bind_pattern(&arm.pat, &st);
                    if let Some(g) = &arm.guard {
                        let gt = self.check_expr(g, Some(&Type::Bool));
                        self.expect_compatible(&Type::Bool, &gt, g.span);
                    }
                    let exp = result_ty.as_ref().or(expected);
                    let bt = self.check_expr(&arm.body, exp);
                    self.pop_scope();
                    if bt != Type::Never {
                        if let Some(prev) = &result_ty {
                            self.expect_compatible(prev, &bt, arm.body.span);
                        } else {
                            result_ty = Some(bt);
                        }
                    }
                }
                result_ty.unwrap_or(Type::Unit)
            }

            ExprKind::Loop { body, .. } => {
                let _ = self.check_block(body, None);
                // If loop breaks with value, infer from break exprs
                find_break_type(body, &self.table.expr_types).unwrap_or(Type::Unit)
            }

            ExprKind::While { cond, body, .. } => {
                let ct = self.check_expr(cond, Some(&Type::Bool));
                self.expect_compatible(&Type::Bool, &ct, cond.span);
                let _ = self.check_block(body, None);
                Type::Unit
            }

            ExprKind::WhileLet {
                pat,
                expr: scrut,
                body,
                ..
            } => {
                let st = self.check_expr(scrut, None);
                self.push_scope();
                self.bind_pattern(pat, &st);
                let _ = self.check_block(body, None);
                self.pop_scope();
                Type::Unit
            }

            ExprKind::For {
                pat, iter, body, ..
            } => {
                let it = self.check_expr(iter, None);
                let elem_ty = match it.deref_all() {
                    Type::Range(e) | Type::Vec(e) | Type::Array(e, _) | Type::BufferVec(e) | Type::Iterator(e) => {
                        e.as_ref().clone()
                    }
                    Type::HashMap(k, v) => Type::Tuple(vec![k.as_ref().clone(), v.as_ref().clone()]),
                    _ => Type::I32,
                };
                self.push_scope();
                self.bind_pattern(pat, &elem_ty);
                let _ = self.check_block(body, None);
                self.pop_scope();
                Type::Unit
            }

            ExprKind::Break { value, .. } => {
                if let Some(v) = value {
                    let _ = self.check_expr(v, None);
                }
                Type::Never
            }

            ExprKind::Continue { .. } => Type::Never,

            ExprKind::Return(val) => {
                let ret_ty = self.current_ret.clone().unwrap_or(Type::Unit);
                if let Some(v) = val {
                    let vt = self.check_expr(v, Some(&ret_ty));
                    self.expect_compatible(&ret_ty, &vt, v.span);
                } else if ret_ty != Type::Unit {
                    self.diags.push(Diagnostic::error(
                        "E0002",
                        format!("expected return value of type `{}`", ret_ty),
                        expr.span,
                    ));
                }
                Type::Never
            }

            ExprKind::Closure {
                params,
                ret_ty,
                body,
            } => {
                let gset: HashSet<String> = self.current_generics.keys().cloned().collect();
                let expected_fn = match expected {
                    Some(Type::Fn { params: ep, ret: er }) => Some((ep.clone(), er.as_ref().clone())),
                    _ => None,
                };
                self.push_scope();
                let mut p_tys = Vec::new();
                for (i, (pname, pty_expr)) in params.iter().enumerate() {
                    let pty = if let Some(te) = pty_expr {
                        self.resolve_type_expr(te, &gset)
                    } else if let Some((ep, _)) = &expected_fn {
                        ep.get(i).cloned().unwrap_or(Type::Unknown)
                    } else {
                        Type::Unknown
                    };
                    self.define_var(pname.clone(), pty.clone(), false, expr.span);
                    p_tys.push(pty);
                }
                let exp_ret = ret_ty
                    .as_ref()
                    .map(|r| self.resolve_type_expr(r, &gset))
                    .or_else(|| expected_fn.map(|(_, er)| er));
                let body_ty = self.check_expr(body, exp_ret.as_ref());
                self.pop_scope();
                Type::Fn {
                    params: p_tys,
                    ret: Box::new(exp_ret.unwrap_or(body_ty)),
                }
            }

            ExprKind::MacroCall {
                name,
                args,
                match_pat,
            } => self.check_macro(name, args, match_pat.as_ref(), expr.span, expected),
        }
    }

    fn check_path_expr(
        &mut self,
        segments: &[String],
        turbofish: &[TypeExpr],
        span: Span,
        expected: Option<&Type>,
    ) -> Type {
        if segments.len() == 2 {
            let lhs = &segments[0];
            let rhs = &segments[1];

            // Option::None / Option::Some / Result::Ok / Result::Err
            if lhs == "Option" && rhs == "None" {
                return match expected {
                    Some(Type::Option(i)) => Type::Option(i.clone()),
                    _ => Type::Option(Box::new(Type::Unknown)),
                };
            }

            // Enum unit variant
            if let Some(einfo) = self.table.enums.get(lhs).cloned() {
                if let Some(v) = einfo.variants.iter().find(|v| &v.name == rhs) {
                    if v.kind_tag == VariantShape::Unit {
                        return Type::Enum(lhs.clone(), Vec::new());
                    }
                    // Tuple variant constructor function
                    return Type::Fn {
                        params: v.fields.iter().map(|(_, t)| t.clone()).collect(),
                        ret: Box::new(Type::Enum(lhs.clone(), Vec::new())),
                    };
                }
            }

            // Associated method / constructor (e.g. `Vec::new`, `BufferVec::new`, `Player::new`)
            if lhs == "Vec" || lhs == "BufferVec" || lhs == "HashMap" || lhs == "String" {
                let _ = turbofish;
                return Type::Unknown;
            }
            let resolved_lhs = if lhs == "Self" {
                self.current_self
                    .as_ref()
                    .map(type_owner_name)
                    .unwrap_or_else(|| lhs.clone())
            } else {
                lhs.clone()
            };
            if let Some(sig) = self.table.methods.get(&(resolved_lhs, rhs.clone())) {
                return Type::Fn {
                    params: sig.params.iter().map(|(_, t, _)| t.clone()).collect(),
                    ret: Box::new(sig.ret.clone()),
                };
            }
        }
        // Fallback: single/nested module function
        if let Some(last) = segments.last() {
            if let Some(sig) = self.table.functions.get(last) {
                return Type::Fn {
                    params: sig.params.iter().map(|(_, t, _)| t.clone()).collect(),
                    ret: Box::new(sig.ret.clone()),
                };
            }
        }
        let _ = span;
        Type::Unknown
    }

    fn check_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        span: Span,
        expected: Option<&Type>,
    ) -> Type {
        // Built-in constructors: Some(v), Ok(v), Err(e)
        if let ExprKind::Ident(name) = &callee.kind {
            if name == "Some" {
                let exp_inner = match expected {
                    Some(Type::Option(i)) => Some(i.as_ref()),
                    _ => None,
                };
                let inner = args
                    .first()
                    .map(|a| self.check_expr(a, exp_inner).concrete_default())
                    .unwrap_or(Type::Unit);
                return Type::Option(Box::new(inner));
            }
            if name == "Ok" {
                let (exp_ok, exp_err) = match expected {
                    Some(Type::Result(o, e)) => (Some(o.as_ref()), e.as_ref().clone()),
                    _ => (None, Type::Unknown),
                };
                let ok = args
                    .first()
                    .map(|a| self.check_expr(a, exp_ok).concrete_default())
                    .unwrap_or(Type::Unit);
                return Type::Result(Box::new(ok), Box::new(exp_err));
            }
            if name == "Err" {
                let (exp_ok, exp_err) = match expected {
                    Some(Type::Result(o, e)) => (o.as_ref().clone(), Some(e.as_ref())),
                    _ => (Type::Unknown, None),
                };
                let err = args
                    .first()
                    .map(|a| self.check_expr(a, exp_err).concrete_default())
                    .unwrap_or(Type::Str);
                return Type::Result(Box::new(exp_ok), Box::new(err));
            }
            if name == "pcall_result" {
                let ok_ty = if let Some(a) = args.first() {
                    match self.check_expr(a, None) {
                        Type::Fn { ret, .. } => ret.concrete_default(),
                        other => other.concrete_default(),
                    }
                } else {
                    Type::Unit
                };
                return Type::Result(Box::new(ok_ty), Box::new(Type::Str));
            }

            // Tuple struct constructor
            if let Some(sinfo) = self.table.structs.get(name).cloned() {
                if sinfo.is_tuple {
                    let mut gmap = HashMap::new();
                    for (arg, (_, ft)) in args.iter().zip(sinfo.fields.iter()) {
                        let at = self.check_expr(arg, Some(ft));
                        infer_generics(ft, &at.concrete_default(), &mut gmap);
                    }
                    let gargs = sinfo
                        .generics
                        .iter()
                        .map(|g| gmap.get(g).cloned().unwrap_or(Type::Unknown))
                        .collect();
                    return Type::Struct(name.clone(), gargs);
                }
            }

            // User / extern function call (including generics & trait bound checks!)
            if let Some(sig) = self.table.functions.get(name).cloned() {
                return self.check_fn_call_sig(&sig, args, &[], span, expected);
            }
        }

        // Associated path calls: Vec::new(), BufferVec::new(), HashMap::new(), Type::method(...)
        if let ExprKind::Path(segs, turbofish) = &callee.kind {
            let gset: HashSet<String> = self.current_generics.keys().cloned().collect();
            let resolved_tf: Vec<Type> = turbofish
                .iter()
                .map(|t| self.resolve_type_expr(t, &gset))
                .collect();

            if segs.len() == 2 {
                let (lhs, rhs) = (&segs[0], &segs[1]);
                if lhs == "Vec" && (rhs == "new" || rhs == "with_capacity") {
                    for a in args {
                        let _ = self.check_expr(a, Some(&Type::USize));
                    }
                    let elem = resolved_tf
                        .first()
                        .cloned()
                        .or_else(|| match expected {
                            Some(Type::Vec(e)) => Some(e.as_ref().clone()),
                            _ => None,
                        })
                        .unwrap_or(Type::Unknown);
                    return Type::Vec(Box::new(elem));
                }
                if lhs == "BufferVec" && (rhs == "new" || rhs == "with_capacity") {
                    for a in args {
                        let _ = self.check_expr(a, Some(&Type::USize));
                    }
                    let elem = resolved_tf
                        .first()
                        .cloned()
                        .or_else(|| match expected {
                            Some(Type::BufferVec(e)) => Some(e.as_ref().clone()),
                            _ => None,
                        })
                        .unwrap_or(Type::Unknown);
                    return Type::BufferVec(Box::new(elem));
                }
                if lhs == "HashMap" && rhs == "new" {
                    let (k, v) = match expected {
                        Some(Type::HashMap(ek, ev)) => (ek.as_ref().clone(), ev.as_ref().clone()),
                        _ => (
                            resolved_tf.first().cloned().unwrap_or(Type::Unknown),
                            resolved_tf.get(1).cloned().unwrap_or(Type::Unknown),
                        ),
                    };
                    return Type::HashMap(Box::new(k), Box::new(v));
                }
                if lhs == "String" && (rhs == "from" || rhs == "new") {
                    for a in args {
                        let _ = self.check_expr(a, Some(&Type::Str));
                    }
                    return Type::Str;
                }
                if lhs == "Option" && rhs == "Some" {
                    let inner = args
                        .first()
                        .map(|a| self.check_expr(a, None).concrete_default())
                        .unwrap_or(Type::Unit);
                    return Type::Option(Box::new(inner));
                }
                if lhs == "Result" && rhs == "Ok" {
                    let ok = args
                        .first()
                        .map(|a| self.check_expr(a, None).concrete_default())
                        .unwrap_or(Type::Unit);
                    return Type::Result(Box::new(ok), Box::new(Type::Unknown));
                }
                if lhs == "Result" && rhs == "Err" {
                    let err = args
                        .first()
                        .map(|a| self.check_expr(a, None).concrete_default())
                        .unwrap_or(Type::Str);
                    return Type::Result(Box::new(Type::Unknown), Box::new(err));
                }
                // Enum tuple variant constructor
                if let Some(einfo) = self.table.enums.get(lhs).cloned() {
                    if let Some(v) = einfo.variants.iter().find(|v| &v.name == rhs) {
                        let mut gmap = HashMap::new();
                        for (arg, (_, ft)) in args.iter().zip(v.fields.iter()) {
                            let at = self.check_expr(arg, Some(ft));
                            infer_generics(ft, &at.concrete_default(), &mut gmap);
                        }
                        let gargs = einfo
                            .generics
                            .iter()
                            .map(|g| gmap.get(g).cloned().unwrap_or(Type::Unknown))
                            .collect();
                        return Type::Enum(lhs.clone(), gargs);
                    }
                }
                // Associated method on struct/enum (`Player::new(...)`, `Self::new(...)`)
                let owner = if lhs == "Self" {
                    self.current_self
                        .as_ref()
                        .map(type_owner_name)
                        .unwrap_or_else(|| lhs.clone())
                } else {
                    lhs.clone()
                };
                if let Some(sig) = self.table.methods.get(&(owner, rhs.clone())).cloned() {
                    return self.check_fn_call_sig(&sig, args, &resolved_tf, span, expected);
                }
            }
            // Generic function with turbofish: `foo::<i32>(...)`
            if let Some(fname) = segs.last() {
                if let Some(sig) = self.table.functions.get(fname).cloned() {
                    return self.check_fn_call_sig(&sig, args, &resolved_tf, span, expected);
                }
            }
        }

        // Calling a closure or fn variable
        let cty = self.check_expr(callee, None);
        if let Type::Fn { params, ret } = cty {
            for (arg, pt) in args.iter().zip(params.iter()) {
                let at = self.check_expr(arg, Some(pt));
                self.expect_compatible(pt, &at, arg.span);
            }
            return *ret;
        }
        for a in args {
            let _ = self.check_expr(a, None);
        }
        Type::Unknown
    }

    fn check_fn_call_sig(
        &mut self,
        sig: &FnSig,
        args: &[Expr],
        turbofish: &[Type],
        span: Span,
        expected: Option<&Type>,
    ) -> Type {
        if args.len() != sig.params.len() && !sig.is_extern {
            self.diags.push(Diagnostic::error(
                "E0002",
                format!(
                    "function `{}` expects {} argument(s), but {} were supplied",
                    sig.name,
                    sig.params.len(),
                    args.len()
                ),
                span,
            ));
        }

        let mut gmap: HashMap<String, Type> = HashMap::new();
        for ((gname, _), targ) in sig.generics.iter().zip(turbofish.iter()) {
            gmap.insert(gname.clone(), targ.clone());
        }
        if let Some(exp) = expected {
            infer_generics(&sig.ret, exp, &mut gmap);
        }

        for (arg, (_, pty, _)) in args.iter().zip(sig.params.iter()) {
            let exp_pty = pty.substitute(&gmap);
            let actual = self.check_expr(arg, Some(&exp_pty));
            infer_generics(pty, &actual.concrete_default(), &mut gmap);
            let final_pty = pty.substitute(&gmap);
            if !matches!(final_pty, Type::Generic(_)) {
                self.expect_compatible(&final_pty, &actual, arg.span);
            }
        }

        // Verify trait bounds on generic parameters!
        if !sig.generics.is_empty() {
            let mut concrete_args = Vec::new();
            for (gname, bounds) in &sig.generics {
                let concrete = gmap
                    .get(gname)
                    .cloned()
                    .unwrap_or(Type::Unknown)
                    .concrete_default();
                for bound in bounds {
                    let owner = type_owner_name(&concrete);
                    let is_generic_bound_in_scope = match &concrete {
                        Type::Generic(outer_g) => self
                            .current_generics
                            .get(outer_g)
                            .map_or(false, |bs| bs.contains(bound)),
                        _ => false,
                    };
                    if !is_generic_bound_in_scope
                        && concrete != Type::Unknown
                        && !self.type_satisfies_trait(&concrete, &owner, bound)
                    {
                        self.diags.push(
                            Diagnostic::error(
                                "E0007",
                                format!(
                                    "the trait bound `{}: {}` is not satisfied",
                                    concrete, bound
                                ),
                                span,
                            )
                            .with_help(format!(
                                "implement `impl {} for {}` or derive `{}`",
                                bound, owner, bound
                            )),
                        );
                    }
                }
                concrete_args.push(concrete);
            }
            if !concrete_args.iter().any(|t| matches!(t, Type::Generic(_))) {
                self.table
                    .generic_calls
                    .insert(span, (sig.name.clone(), concrete_args));
            }
        }

        sig.ret.substitute(&gmap)
    }

    fn type_satisfies_trait(&self, ty: &Type, owner: &str, trait_name: &str) -> bool {
        if self.table.trait_impls.contains_key(&(owner.to_string(), trait_name.to_string())) {
            return true;
        }
        // Built-in primitives satisfy Clone, Copy, Debug, PartialEq, Default
        if matches!(
            trait_name,
            "Clone" | "Debug" | "PartialEq" | "Default" | "Display"
        ) && (ty.is_numeric() || matches!(ty, Type::Bool | Type::Str | Type::Char))
        {
            return true;
        }
        if trait_name == "Copy" && ty.is_copy(&self.table.copy_types) {
            return true;
        }
        false
    }

    fn check_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        turbofish: &[TypeExpr],
        args: &[Expr],
        span: Span,
        expected: Option<&Type>,
    ) -> Type {
        let rty = self.check_expr(receiver, None);
        let base = rty.deref_all().clone();
        let gset: HashSet<String> = self.current_generics.keys().cloned().collect();
        let resolved_tf: Vec<Type> = turbofish
            .iter()
            .map(|t| self.resolve_type_expr(t, &gset))
            .collect();

        // 1. User-defined methods on Struct / Enum
        let owner = type_owner_name(&base);
        if let Some(sig) = self.table.methods.get(&(owner.clone(), method.to_string())).cloned() {
            if let Some((_, _, Some(SelfKind::RefMut))) = sig.params.first() {
                self.check_target_mutability(receiver);
            }
            let mut gmap = HashMap::new();
            match &base {
                Type::Struct(sname, sargs) => {
                    if let Some(si) = self.table.structs.get(sname) {
                        for (g, a) in si.generics.iter().zip(sargs.iter()) {
                            gmap.insert(g.clone(), a.clone());
                        }
                    }
                }
                Type::Enum(ename, eargs) => {
                    if let Some(ei) = self.table.enums.get(ename) {
                        for (g, a) in ei.generics.iter().zip(eargs.iter()) {
                            gmap.insert(g.clone(), a.clone());
                        }
                    }
                }
                _ => {}
            }
            for (arg, (_, pty, _)) in args.iter().zip(sig.params.iter().skip(1)) {
                let exp = pty.substitute(&gmap);
                let actual = self.check_expr(arg, Some(&exp));
                infer_generics(pty, &actual.concrete_default(), &mut gmap);
                let final_pty = pty.substitute(&gmap);
                if !matches!(final_pty, Type::Generic(_)) {
                    self.expect_compatible(&final_pty, &actual, arg.span);
                }
            }
            self.table.method_resolutions.insert(
                span,
                MethodResolution {
                    owner,
                    method: method.to_string(),
                    is_extern_method: false,
                    is_builtin: false,
                    self_kind: sig.params.first().and_then(|p| p.2),
                },
            );
            return sig.ret.substitute(&gmap);
        }

        // 2. Method call on generic type parameter `T: Trait`
        if let Type::Generic(gname) = &base {
            if let Some(bounds) = self.current_generics.get(gname).cloned() {
                for bound in bounds {
                    if let Some(tinfo) = self.table.traits.get(&bound).cloned() {
                        if let Some(sig) = tinfo.methods.get(method) {
                            if let Some((_, _, Some(SelfKind::RefMut))) = sig.params.first() {
                                self.check_target_mutability(receiver);
                            }
                            for (arg, (_, pty, _)) in args.iter().zip(sig.params.iter().skip(1)) {
                                let _ = self.check_expr(arg, Some(pty));
                            }
                            self.table.method_resolutions.insert(
                                span,
                                MethodResolution {
                                    owner: gname.clone(),
                                    method: method.to_string(),
                                    is_extern_method: false,
                                    is_builtin: false,
                                    self_kind: sig.params.first().and_then(|p| p.2),
                                },
                            );
                            return sig.ret.clone();
                        }
                    }
                }
            }
        }

        // 3. Extern type methods (e.g. Roblox Vector3:Dot, Instance:FindFirstChild)
        if let Type::Extern(ename) = &base {
            if let Some(emethods) = self.table.extern_types.get(ename).cloned() {
                if let Some(sig) = emethods.get(method) {
                    self.check_roblox_side(ename, method, span);
                    for (arg, (_, pty, _)) in args.iter().zip(sig.params.iter().skip(1)) {
                        let at = self.check_expr(arg, Some(pty));
                        self.expect_compatible(pty, &at, arg.span);
                    }
                    self.table.method_resolutions.insert(
                        span,
                        MethodResolution {
                            owner: ename.clone(),
                            method: method.to_string(),
                            is_extern_method: true,
                            is_builtin: false,
                            self_kind: sig.params.first().and_then(|p| p.2),
                        },
                    );
                    return sig.ret.clone();
                }
            }
        }

        // 4. Built-in container, Option, Result, Iterator, Range, String, and numeric methods
        self.table.method_resolutions.insert(
            span,
            MethodResolution {
                owner: owner.clone(),
                method: method.to_string(),
                is_extern_method: false,
                is_builtin: true,
                self_kind: None,
            },
        );
        self.check_builtin_method(&base, receiver, method, &resolved_tf, args, span, expected)
    }

    fn check_builtin_method(
        &mut self,
        base: &Type,
        receiver: &Expr,
        method: &str,
        turbofish: &[Type],
        args: &[Expr],
        span: Span,
        expected: Option<&Type>,
    ) -> Type {
        // Universal `.clone()` / `.to_string()`
        if method == "clone" {
            return base.clone();
        }
        if method == "to_string" {
            return Type::Str;
        }

        match base {
            Type::Vec(elem) => match method {
                "push" => {
                    self.check_target_mutability(receiver);
                    if let Some(a) = args.first() {
                        let at = self.check_expr(a, Some(elem));
                        self.expect_compatible(elem, &at, a.span);
                    }
                    Type::Unit
                }
                "pop" => {
                    self.check_target_mutability(receiver);
                    Type::Option(elem.clone())
                }
                "len" => Type::USize,
                "is_empty" => Type::Bool,
                "clear" | "reverse" | "sort" => {
                    self.check_target_mutability(receiver);
                    Type::Unit
                }
                "get" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(&Type::USize));
                    }
                    Type::Option(elem.clone())
                }
                "first" | "last" => Type::Option(elem.clone()),
                "remove" | "swap_remove" => {
                    self.check_target_mutability(receiver);
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(&Type::USize));
                    }
                    elem.as_ref().clone()
                }
                "contains" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(elem));
                    }
                    Type::Bool
                }
                "iter" | "into_iter" => Type::Iterator(elem.clone()),
                _ => {
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    Type::Unknown
                }
            },

            Type::BufferVec(elem) => match method {
                "iter" | "into_iter" => Type::Iterator(elem.clone()),
                "push" => {
                    self.check_target_mutability(receiver);
                    if let Some(a) = args.first() {
                        let at = self.check_expr(a, Some(elem));
                        self.expect_compatible(elem, &at, a.span);
                    }
                    Type::Unit
                }
                "pop" => {
                    self.check_target_mutability(receiver);
                    Type::Option(elem.clone())
                }
                "len" | "capacity" => Type::USize,
                "is_empty" => Type::Bool,
                "clear" => {
                    self.check_target_mutability(receiver);
                    Type::Unit
                }
                "get" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(&Type::USize));
                    }
                    elem.as_ref().clone()
                }
                "set" => {
                    self.check_target_mutability(receiver);
                    if let Some(i) = args.first() {
                        let _ = self.check_expr(i, Some(&Type::USize));
                    }
                    if let Some(v) = args.get(1) {
                        let vt = self.check_expr(v, Some(elem));
                        self.expect_compatible(elem, &vt, v.span);
                    }
                    Type::Unit
                }
                _ => Type::Unknown,
            },

            Type::Array(elem, _) => match method {
                "len" => Type::USize,
                "is_empty" => Type::Bool,
                "iter" | "into_iter" => Type::Iterator(elem.clone()),
                _ => Type::Unknown,
            },

            Type::HashMap(k, v) => match method {
                "insert" => {
                    self.check_target_mutability(receiver);
                    if let Some(ak) = args.first() {
                        let kt = self.check_expr(ak, Some(k));
                        self.expect_compatible(k, &kt, ak.span);
                    }
                    if let Some(av) = args.get(1) {
                        let vt = self.check_expr(av, Some(v));
                        self.expect_compatible(v, &vt, av.span);
                    }
                    Type::Option(v.clone())
                }
                "get" => {
                    if let Some(ak) = args.first() {
                        let _ = self.check_expr(ak, Some(k));
                    }
                    Type::Option(v.clone())
                }
                "remove" => {
                    self.check_target_mutability(receiver);
                    if let Some(ak) = args.first() {
                        let _ = self.check_expr(ak, Some(k));
                    }
                    Type::Option(v.clone())
                }
                "contains_key" => {
                    if let Some(ak) = args.first() {
                        let _ = self.check_expr(ak, Some(k));
                    }
                    Type::Bool
                }
                "len" => Type::USize,
                "is_empty" => Type::Bool,
                "clear" => {
                    self.check_target_mutability(receiver);
                    Type::Unit
                }
                "keys" => Type::Vec(k.clone()),
                "values" => Type::Vec(v.clone()),
                _ => Type::Unknown,
            },

            Type::Option(inner) => match method {
                "is_some" | "is_none" => Type::Bool,
                "unwrap" | "expect" => {
                    for a in args {
                        let _ = self.check_expr(a, Some(&Type::Str));
                    }
                    inner.as_ref().clone()
                }
                "unwrap_or" => {
                    if let Some(a) = args.first() {
                        let at = self.check_expr(a, Some(inner));
                        self.expect_compatible(inner, &at, a.span);
                    }
                    inner.as_ref().clone()
                }
                "unwrap_or_else" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: Vec::new(),
                                ret: inner.clone(),
                            }),
                        );
                    }
                    inner.as_ref().clone()
                }
                "map" => {
                    if let Some(a) = args.first() {
                        let fty = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: vec![inner.as_ref().clone()],
                                ret: Box::new(Type::Unknown),
                            }),
                        );
                        if let Type::Fn { ret, .. } = fty {
                            return Type::Option(ret);
                        }
                    }
                    Type::Option(Box::new(Type::Unknown))
                }
                "and_then" => {
                    if let Some(a) = args.first() {
                        let fty = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: vec![inner.as_ref().clone()],
                                ret: Box::new(Type::Unknown),
                            }),
                        );
                        if let Type::Fn { ret, .. } = fty {
                            return *ret;
                        }
                    }
                    Type::Option(Box::new(Type::Unknown))
                }
                "ok_or" => {
                    let et = args
                        .first()
                        .map(|a| self.check_expr(a, None).concrete_default())
                        .unwrap_or(Type::Str);
                    Type::Result(inner.clone(), Box::new(et))
                }
                _ => Type::Unknown,
            },

            Type::Result(ok, err) => match method {
                "is_ok" | "is_err" => Type::Bool,
                "unwrap" | "expect" => {
                    for a in args {
                        let _ = self.check_expr(a, Some(&Type::Str));
                    }
                    ok.as_ref().clone()
                }
                "unwrap_err" => err.as_ref().clone(),
                "unwrap_or" => {
                    if let Some(a) = args.first() {
                        let at = self.check_expr(a, Some(ok));
                        self.expect_compatible(ok, &at, a.span);
                    }
                    ok.as_ref().clone()
                }
                "ok" => Type::Option(ok.clone()),
                "map" => {
                    if let Some(a) = args.first() {
                        let fty = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: vec![ok.as_ref().clone()],
                                ret: Box::new(Type::Unknown),
                            }),
                        );
                        if let Type::Fn { ret, .. } = fty {
                            return Type::Result(ret, err.clone());
                        }
                    }
                    Type::Result(Box::new(Type::Unknown), err.clone())
                }
                "map_err" => {
                    if let Some(a) = args.first() {
                        let fty = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: vec![err.as_ref().clone()],
                                ret: Box::new(Type::Unknown),
                            }),
                        );
                        if let Type::Fn { ret, .. } = fty {
                            return Type::Result(ok.clone(), ret);
                        }
                    }
                    Type::Result(ok.clone(), Box::new(Type::Unknown))
                }
                _ => Type::Unknown,
            },

            Type::Iterator(elem) | Type::Range(elem) => match method {
                "iter" | "into_iter" => Type::Iterator(elem.clone()),
                "map" => {
                    let mut out_elem = Type::Unknown;
                    if let Some(a) = args.first() {
                        let fty = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: vec![elem.as_ref().clone()],
                                ret: Box::new(Type::Unknown),
                            }),
                        );
                        if let Type::Fn { ret, .. } = fty {
                            out_elem = ret.concrete_default();
                        }
                    }
                    Type::Iterator(Box::new(out_elem))
                }
                "filter" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(
                            a,
                            Some(&Type::Fn {
                                params: vec![elem.as_ref().clone()],
                                ret: Box::new(Type::Bool),
                            }),
                        );
                    }
                    Type::Iterator(elem.clone())
                }
                "enumerate" => Type::Iterator(Box::new(Type::Tuple(vec![
                    Type::USize,
                    elem.as_ref().clone(),
                ]))),
                "step_by" => {
                    if let [arg] = args {
                        let ty = self.check_expr(arg, Some(&Type::USize));
                        let invalid = match &arg.kind {
                            ExprKind::Int(n, _) => *n <= 0,
                            ExprKind::Unary { op: UnaryOp::Neg, expr } => {
                                matches!(expr.kind, ExprKind::Int(..))
                            }
                            _ => false,
                        };
                        if invalid || !ty.is_int() && !matches!(ty, Type::Error | Type::Unknown) {
                            self.diags.push(Diagnostic::error(
                                "E0002",
                                "`step_by` requires a positive integer",
                                arg.span,
                            ));
                        }
                    } else {
                        self.diags.push(Diagnostic::error(
                            "E0002",
                            "`step_by` expects exactly one argument",
                            span,
                        ));
                    }
                    Type::Iterator(elem.clone())
                }
                "take" | "skip" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(&Type::USize));
                    }
                    Type::Iterator(elem.clone())
                }
                "sum" | "product" => expected
                    .cloned()
                    .or_else(|| turbofish.first().cloned())
                    .unwrap_or_else(|| elem.as_ref().clone()),
                "count" => Type::USize,
                "fold" => {
                    let init_ty = args
                        .first()
                        .map(|a| self.check_expr(a, expected).concrete_default())
                        .unwrap_or(Type::Unknown);
                    if let Some(f) = args.get(1) {
                        let _ = self.check_expr(
                            f,
                            Some(&Type::Fn {
                                params: vec![init_ty.clone(), elem.as_ref().clone()],
                                ret: Box::new(init_ty.clone()),
                            }),
                        );
                    }
                    init_ty
                }
                "collect" => Type::Vec(elem.clone()),
                "any" | "all" => {
                    if let Some(f) = args.first() {
                        let _ = self.check_expr(
                            f,
                            Some(&Type::Fn {
                                params: vec![elem.as_ref().clone()],
                                ret: Box::new(Type::Bool),
                            }),
                        );
                    }
                    Type::Bool
                }
                "find" => {
                    if let Some(f) = args.first() {
                        let _ = self.check_expr(
                            f,
                            Some(&Type::Fn {
                                params: vec![elem.as_ref().clone()],
                                ret: Box::new(Type::Bool),
                            }),
                        );
                    }
                    Type::Option(elem.clone())
                }
                "for_each" => {
                    if let Some(f) = args.first() {
                        let _ = self.check_expr(
                            f,
                            Some(&Type::Fn {
                                params: vec![elem.as_ref().clone()],
                                ret: Box::new(Type::Unit),
                            }),
                        );
                    }
                    Type::Unit
                }
                "min" | "max" => Type::Option(elem.clone()),
                _ => Type::Unknown,
            },

            Type::Str => match method {
                "len" => Type::USize,
                "is_empty" | "contains" | "starts_with" | "ends_with" => {
                    for a in args {
                        let _ = self.check_expr(a, Some(&Type::Str));
                    }
                    Type::Bool
                }
                "to_uppercase" | "to_lowercase" | "trim" | "replace" | "repeat" | "as_str" => {
                    for a in args {
                        let _ = self.check_expr(a, None);
                    }
                    Type::Str
                }
                "push_str" => {
                    self.check_target_mutability(receiver);
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(&Type::Str));
                    }
                    Type::Unit
                }
                "split" => {
                    if let Some(a) = args.first() {
                        let _ = self.check_expr(a, Some(&Type::Str));
                    }
                    Type::Vec(Box::new(Type::Str))
                }
                "parse" => {
                    let target = turbofish
                        .first()
                        .cloned()
                        .or_else(|| match expected {
                            Some(Type::Result(ok, _)) => Some(ok.as_ref().clone()),
                            _ => None,
                        })
                        .unwrap_or(Type::F64);
                    Type::Result(Box::new(target), Box::new(Type::Str))
                }
                _ => Type::Unknown,
            },

            t if t.is_numeric() => match method {
                "abs" | "sqrt" | "sin" | "cos" | "tan" | "floor" | "ceil" | "round" | "powf"
                | "powi" | "min" | "max" | "clamp" => {
                    for a in args {
                        let _ = self.check_expr(a, Some(t));
                    }
                    t.clone()
                }
                _ => {
                    let _ = span;
                    Type::Unknown
                }
            },

            _ => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                Type::Unknown
            }
        }
    }

    fn check_macro(
        &mut self,
        name: &str,
        args: &[Expr],
        match_pat: Option<&Pattern>,
        _span: Span,
        expected: Option<&Type>,
    ) -> Type {
        match name {
            "println" | "print" | "eprintln" => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                Type::Unit
            }
            "format" => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                Type::Str
            }
            "vec" => {
                let exp_elem = match expected {
                    Some(Type::Vec(e)) => Some(e.as_ref()),
                    _ => None,
                };
                let mut elem = exp_elem.cloned().unwrap_or(Type::Unknown);
                for a in args {
                    let at = self.check_expr(a, exp_elem);
                    if elem == Type::Unknown {
                        elem = at.concrete_default();
                    }
                }
                Type::Vec(Box::new(elem))
            }
            "vec_repeat" => {
                let exp_elem = match expected {
                    Some(Type::Vec(e)) => Some(e.as_ref()),
                    _ => None,
                };
                let val_ty = args
                    .first()
                    .map(|a| self.check_expr(a, exp_elem).concrete_default())
                    .unwrap_or(Type::Unknown);
                if let Some(c) = args.get(1) {
                    let _ = self.check_expr(c, Some(&Type::USize));
                }
                Type::Vec(Box::new(val_ty))
            }
            "assert" => {
                if let Some(a) = args.first() {
                    let ct = self.check_expr(a, Some(&Type::Bool));
                    self.expect_compatible(&Type::Bool, &ct, a.span);
                }
                for a in args.iter().skip(1) {
                    let _ = self.check_expr(a, None);
                }
                Type::Unit
            }
            "assert_eq" | "assert_ne" => {
                if let (Some(a), Some(b)) = (args.first(), args.get(1)) {
                    let at = self.check_expr(a, None);
                    let bt = self.check_expr(b, Some(&at));
                    self.expect_compatible(&at, &bt, b.span);
                }
                for a in args.iter().skip(2) {
                    let _ = self.check_expr(a, None);
                }
                Type::Unit
            }
            "panic" | "todo" | "unreachable" => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                Type::Never
            }
            "dbg" => {
                if let Some(a) = args.first() {
                    self.check_expr(a, expected)
                } else {
                    Type::Unit
                }
            }
            "matches" => {
                if let Some(a) = args.first() {
                    let _ = self.check_expr(a, None);
                }
                let _ = match_pat;
                Type::Bool
            }
            "spawn" => {
                let inner = args
                    .first()
                    .map(|a| match self.check_expr(a, None) {
                        Type::Future(t) => t.concrete_default(),
                        other => other.concrete_default(),
                    })
                    .unwrap_or(Type::Unit);
                Type::TaskHandle(Box::new(inner))
            }
            "try_pcall" => {
                let inner = args
                    .first()
                    .map(|a| self.check_expr(a, None).concrete_default())
                    .unwrap_or(Type::Unit);
                Type::Result(Box::new(inner), Box::new(Type::Str))
            }
            _ => {
                for a in args {
                    let _ = self.check_expr(a, None);
                }
                Type::Unknown
            }
        }
    }

    // ==================== MUTABILITY & EXHAUSTIVENESS ====================

    fn check_target_mutability(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if let Some(b) = self.lookup_var(name).cloned() {
                    let is_ref_mut = matches!(b.ty, Type::Ref { is_mut: true, .. });
                    if !b.is_mut && !is_ref_mut {
                        self.diags.push(
                            Diagnostic::error(
                                "E0003",
                                format!("cannot mutate immutable variable `{}`", name),
                                expr.span,
                            )
                            .with_label("cannot mutate here")
                            .with_secondary(b.span, format!("`{}` was declared immutable here", name))
                            .with_help(format!("consider changing this to be mutable: `let mut {}`", name)),
                        );
                    }
                } else if self.table.consts.contains_key(name) {
                    self.diags.push(Diagnostic::error(
                        "E0003",
                        format!("cannot mutate constant `{}`", name),
                        expr.span,
                    ));
                }
            }
            ExprKind::Field { expr: inner, .. }
            | ExprKind::TupleIndex { expr: inner, .. }
            | ExprKind::Index { expr: inner, .. }
            | ExprKind::Deref(inner) => {
                self.check_target_mutability(inner);
            }
            _ => {}
        }
    }

    fn check_match_exhaustiveness(&mut self, scrut_ty: &Type, arms: &[MatchArm], span: Span) {
        let base = scrut_ty.deref_all();
        let mut has_wildcard = false;
        let mut covered_variants: HashSet<String> = HashSet::new();
        let mut covered_bools: HashSet<bool> = HashSet::new();

        for arm in arms {
            // Guarded arms cannot guarantee coverage!
            if arm.guard.is_some() {
                continue;
            }
            collect_pattern_coverage(&arm.pat, &mut has_wildcard, &mut covered_variants, &mut covered_bools);
        }

        if has_wildcard {
            return;
        }

        match base {
            Type::Enum(ename, _) => {
                if let Some(einfo) = self.table.enums.get(ename) {
                    let missing: Vec<String> = einfo
                        .variants
                        .iter()
                        .filter(|v| !covered_variants.contains(&v.name))
                        .map(|v| format!("{}::{}", ename, v.name))
                        .collect();
                    if !missing.is_empty() {
                        self.diags.push(
                            Diagnostic::error(
                                "E0005",
                                format!(
                                    "non-exhaustive `match`: missing pattern(s) {}",
                                    missing.join(", ")
                                ),
                                span,
                            )
                            .with_label("patterns not covered")
                            .with_help(format!(
                                "add arm(s) for `{}` or a wildcard `_ => ...`",
                                missing.join("`, `")
                            )),
                        );
                    }
                }
            }
            Type::Option(_) => {
                let mut missing = Vec::new();
                if !covered_variants.contains("Some") {
                    missing.push("Some(_)");
                }
                if !covered_variants.contains("None") {
                    missing.push("None");
                }
                if !missing.is_empty() {
                    self.diags.push(
                        Diagnostic::error(
                            "E0005",
                            format!("non-exhaustive `match` on `Option`: missing {}", missing.join(", ")),
                            span,
                        )
                        .with_help("handle both `Some(v)` and `None`, or add `_ => ...`"),
                    );
                }
            }
            Type::Result(_, _) => {
                let mut missing = Vec::new();
                if !covered_variants.contains("Ok") {
                    missing.push("Ok(_)");
                }
                if !covered_variants.contains("Err") {
                    missing.push("Err(_)");
                }
                if !missing.is_empty() {
                    self.diags.push(
                        Diagnostic::error(
                            "E0005",
                            format!("non-exhaustive `match` on `Result`: missing {}", missing.join(", ")),
                            span,
                        )
                        .with_help("handle both `Ok(v)` and `Err(e)`, or add `_ => ...`"),
                    );
                }
            }
            Type::Bool => {
                let mut missing = Vec::new();
                if !covered_bools.contains(&true) {
                    missing.push("true");
                }
                if !covered_bools.contains(&false) {
                    missing.push("false");
                }
                if !missing.is_empty() {
                    self.diags.push(Diagnostic::error(
                        "E0005",
                        format!("non-exhaustive `match` on `bool`: missing {}", missing.join(", ")),
                        span,
                    ));
                }
            }
            Type::Unknown | Type::Error | Type::Tuple(_) => {}
            _ => {
                self.diags.push(
                    Diagnostic::error(
                        "E0005",
                        format!("non-exhaustive `match` on `{}`: missing wildcard `_` arm", base),
                        span,
                    )
                    .with_help("add a catch-all arm `_ => ...`"),
                );
            }
        }
    }

    fn unify_numeric(&mut self, a: &Type, b: &Type, span: Span) -> Type {
        if *a == Type::Unknown || *a == Type::Error {
            return b.clone();
        }
        if *b == Type::Unknown || *b == Type::Error {
            return a.clone();
        }
        if a == b {
            return a.clone();
        }
        if *a == Type::IntVar && b.is_int() {
            return b.clone();
        }
        if *b == Type::IntVar && a.is_int() {
            return a.clone();
        }
        if *a == Type::FloatVar && b.is_float() {
            return b.clone();
        }
        if *b == Type::FloatVar && a.is_float() {
            return a.clone();
        }
        if a.is_int() && b.is_int() {
            return a.clone();
        }
        if a.is_float() && b.is_float() {
            return a.clone();
        }
        self.diags.push(
            Diagnostic::error(
                "E0002",
                format!("mismatched types in arithmetic operation: `{}` and `{}`", a, b),
                span,
            )
            .with_help("cast explicitly using `as f64` or `as i32`"),
        );
        Type::Error
    }

    fn expect_compatible(&mut self, expected: &Type, actual: &Type, span: Span) {
        if !types_compatible(expected, actual) {
            self.diags.push(
                Diagnostic::error(
                    "E0002",
                    format!("mismatched types: expected `{}`, found `{}`", expected, actual),
                    span,
                )
                .with_label(format!("expected `{}`, found `{}`", expected, actual)),
            );
        }
    }
}

fn collect_pattern_coverage(
    pat: &Pattern,
    has_wildcard: &mut bool,
    variants: &mut HashSet<String>,
    bools: &mut HashSet<bool>,
) {
    match &pat.kind {
        PatternKind::Wildcard | PatternKind::Ident { .. } => *has_wildcard = true,
        PatternKind::Bool(b) => {
            bools.insert(*b);
        }
        PatternKind::Path(p)
        | PatternKind::TupleStruct { path: p, .. }
        | PatternKind::Struct { path: p, .. } => {
            if let Some(last) = p.last() {
                variants.insert(last.clone());
            }
        }
        PatternKind::Or(alts) => {
            for a in alts {
                collect_pattern_coverage(a, has_wildcard, variants, bools);
            }
        }
        _ => {}
    }
}

fn types_compatible(expected: &Type, actual: &Type) -> bool {
    if expected == actual {
        return true;
    }
    if matches!(
        expected,
        Type::Unknown | Type::Error | Type::Never | Type::Generic(_)
    ) || matches!(
        actual,
        Type::Unknown | Type::Error | Type::Never | Type::Generic(_)
    ) {
        return true;
    }
    if *expected == Type::IntVar && actual.is_int() {
        return true;
    }
    if *actual == Type::IntVar && expected.is_int() {
        return true;
    }
    if *expected == Type::FloatVar && actual.is_float() {
        return true;
    }
    if *actual == Type::FloatVar && expected.is_float() {
        return true;
    }
    // Allow compatible integer widths cleanly (e.g. usize <-> i32) while keeping int vs float strict!
    if expected.is_int() && actual.is_int() {
        return true;
    }
    if expected.is_float() && actual.is_float() {
        return true;
    }
    match (expected, actual) {
        (Type::Ref { is_mut: em, inner: ei }, Type::Ref { is_mut: am, inner: ai }) => {
            (!*em || *am) && types_compatible(ei, ai)
        }
        // Ergonomic auto-deref for value comparisons/reads
        (Type::Ref { is_mut: false, inner }, other) | (other, Type::Ref { is_mut: false, inner }) => {
            types_compatible(inner, other)
        }
        (Type::Option(a), Type::Option(b)) => types_compatible(a, b),
        (Type::Result(ao, ae), Type::Result(bo, be)) => {
            types_compatible(ao, bo) && types_compatible(ae, be)
        }
        (Type::Vec(a), Type::Vec(b))
        | (Type::BufferVec(a), Type::BufferVec(b))
        | (Type::Iterator(a), Type::Iterator(b))
        | (Type::Range(a), Type::Range(b)) => types_compatible(a, b),
        (Type::Array(a, _), Type::Array(b, _)) => types_compatible(a, b),
        (Type::HashMap(ak, av), Type::HashMap(bk, bv)) => {
            types_compatible(ak, bk) && types_compatible(av, bv)
        }
        (Type::Tuple(a), Type::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| types_compatible(x, y))
        }
        (Type::Struct(na, aa), Type::Struct(nb, ab)) | (Type::Enum(na, aa), Type::Enum(nb, ab)) => {
            na == nb
                && (aa.is_empty()
                    || ab.is_empty()
                    || aa.iter().zip(ab.iter()).all(|(x, y)| types_compatible(x, y)))
        }
        (Type::Fn { params: pa, ret: ra }, Type::Fn { params: pb, ret: rb }) => {
            pa.len() == pb.len()
                && pa.iter().zip(pb.iter()).all(|(x, y)| types_compatible(x, y))
                && types_compatible(ra, rb)
        }
        _ => false,
    }
}

pub fn type_owner_name(ty: &Type) -> String {
    match ty.deref_all() {
        Type::Struct(n, _) | Type::Enum(n, _) | Type::Extern(n) | Type::Generic(n) => n.clone(),
        Type::Vec(_) => "Vec".into(),
        Type::BufferVec(_) => "BufferVec".into(),
        Type::HashMap(_, _) => "HashMap".into(),
        Type::Option(_) => "Option".into(),
        Type::Result(_, _) => "Result".into(),
        Type::Str => "String".into(),
        other => format!("{}", other),
    }
}

fn build_generic_map(params: &[String], args: &[Type]) -> HashMap<String, Type> {
    params
        .iter()
        .zip(args.iter())
        .map(|(p, a)| (p.clone(), a.clone()))
        .collect()
}

fn infer_generics(pattern: &Type, actual: &Type, map: &mut HashMap<String, Type>) {
    if matches!(actual, Type::Unknown | Type::Error | Type::Never) {
        return;
    }
    match (pattern, actual) {
        (Type::Generic(g), a) => {
            map.entry(g.clone()).or_insert_with(|| a.clone());
        }
        (Type::Ref { inner: pi, .. }, Type::Ref { inner: ai, .. }) => infer_generics(pi, ai, map),
        (Type::Ref { inner: pi, .. }, a) => infer_generics(pi, a, map),
        (Type::Vec(p), Type::Vec(a))
        | (Type::BufferVec(p), Type::BufferVec(a))
        | (Type::Option(p), Type::Option(a)) => infer_generics(p, a, map),
        (Type::Result(po, pe), Type::Result(ao, ae)) => {
            infer_generics(po, ao, map);
            infer_generics(pe, ae, map);
        }
        (Type::HashMap(pk, pv), Type::HashMap(ak, av)) => {
            infer_generics(pk, ak, map);
            infer_generics(pv, av, map);
        }
        (Type::Struct(_, pa), Type::Struct(_, aa)) | (Type::Enum(_, pa), Type::Enum(_, aa)) => {
            for (p, a) in pa.iter().zip(aa.iter()) {
                infer_generics(p, a, map);
            }
        }
        (Type::Tuple(pa), Type::Tuple(aa)) => {
            for (p, a) in pa.iter().zip(aa.iter()) {
                infer_generics(p, a, map);
            }
        }
        _ => {}
    }
}

fn find_break_type(block: &Block, expr_types: &HashMap<Span, Type>) -> Option<Type> {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => {
                if let Some(t) = find_break_in_expr(e, expr_types) {
                    return Some(t);
                }
            }
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        if let Some(t) = find_break_in_expr(tail, expr_types) {
            return Some(t);
        }
    }
    None
}

fn find_break_in_expr(expr: &Expr, expr_types: &HashMap<Span, Type>) -> Option<Type> {
    match &expr.kind {
        ExprKind::Break { value: Some(v), .. } => expr_types.get(&v.span).cloned(),
        ExprKind::If {
            then_branch,
            else_branch,
            ..
        } => find_break_type(then_branch, expr_types)
            .or_else(|| else_branch.as_ref().and_then(|e| find_break_in_expr(e, expr_types))),
        ExprKind::Match { arms, .. } => arms
            .iter()
            .find_map(|a| find_break_in_expr(&a.body, expr_types)),
        ExprKind::Block(b) => find_break_type(b, expr_types),
        _ => None,
    }
}
