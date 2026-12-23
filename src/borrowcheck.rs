use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::span::{SafetyMode, Span};
use crate::types::{Type, TypeTable};

#[derive(Debug, Clone)]
enum VarState {
    Owned,
    Moved(Span),
}

#[derive(Debug, Clone)]
struct LocalVar {
    ty: Type,
    is_mut: bool,
    is_param: bool,
    state: VarState,
    /// If this variable holds a reference (`let r = &x`), tracks which root variable it borrows
    borrows_target: Option<String>,
    scope_depth: usize,
    decl_span: Span,
}

#[derive(Debug, Clone)]
struct ActiveLoan {
    target: String,
    holder: Option<String>,
    is_mut: bool,
    span: Span,
    /// Non-Lexical Lifetime: statement index in owning block where holder is last used
    expires_after_stmt: Option<(usize, usize)>, // (block_id, stmt_idx)
    scope_depth: usize,
}

pub struct BorrowChecker<'a> {
    mode: SafetyMode,
    types: &'a TypeTable,
    diags: &'a mut Diagnostics,
    vars: HashMap<String, LocalVar>,
    scope_stack: Vec<Vec<(String, Option<LocalVar>)>>, // shadowed var restoration
    loans: Vec<ActiveLoan>,
    next_block_id: usize,
    loop_depth_stack: Vec<usize>, // scope_depth at entry of each enclosing loop
    /// Tracks which variables in each function are moved before scope exit (for RAII Drop!)
    pub moved_vars_per_fn: HashMap<String, HashSet<String>>,
    current_fn_name: String,
}

impl<'a> BorrowChecker<'a> {
    pub fn new(mode: SafetyMode, types: &'a TypeTable, diags: &'a mut Diagnostics) -> Self {
        Self {
            mode,
            types,
            diags,
            vars: HashMap::new(),
            scope_stack: Vec::new(),
            loans: Vec::new(),
            next_block_id: 0,
            loop_depth_stack: Vec::new(),
            moved_vars_per_fn: HashMap::new(),
            current_fn_name: String::new(),
        }
    }

    pub fn check_program(mut self, program: &Program) -> HashMap<String, HashSet<String>> {
        if self.mode == SafetyMode::Easy {
            return self.moved_vars_per_fn;
        }
        for item in &program.items {
            match item {
                Item::Fn(f) => self.check_fn(f, None),
                Item::Impl(imp) => {
                    let owner = match &imp.target_ty {
                        TypeExpr::Path { segments, .. } => segments.last().cloned().unwrap_or_default(),
                        _ => String::new(),
                    };
                    for m in &imp.methods {
                        self.check_fn(m, Some(&owner));
                    }
                }
                _ => {}
            }
        }
        self.moved_vars_per_fn
    }

    fn scope_depth(&self) -> usize {
        self.scope_stack.len()
    }

    fn push_scope(&mut self) {
        self.scope_stack.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        let depth = self.scope_depth();
        if let Some(entries) = self.scope_stack.pop() {
            for (name, prev) in entries.into_iter().rev() {
                if let Some(old) = prev {
                    self.vars.insert(name, old);
                } else {
                    self.vars.remove(&name);
                }
            }
        }
        self.loans.retain(|l| l.scope_depth < depth);
    }

    fn define_var(
        &mut self,
        name: String,
        ty: Type,
        is_mut: bool,
        is_param: bool,
        borrows_target: Option<String>,
        span: Span,
    ) {
        let depth = self.scope_depth();
        let prev = self.vars.insert(
            name.clone(),
            LocalVar {
                ty,
                is_mut,
                is_param,
                state: VarState::Owned,
                borrows_target,
                scope_depth: depth,
                decl_span: span,
            },
        );
        if let Some(top) = self.scope_stack.last_mut() {
            top.push((name, prev));
        }
    }

    fn check_fn(&mut self, f: &FnDecl, owner: Option<&str>) {
        let Some(body) = &f.body else { return };
        self.vars.clear();
        self.scope_stack.clear();
        self.loans.clear();
        self.loop_depth_stack.clear();
        self.current_fn_name = match owner {
            Some(o) => format!("{}::{}", o, f.name),
            None => f.name.clone(),
        };

        self.push_scope();
        let sig = owner
            .and_then(|o| self.types.methods.get(&(o.to_string(), f.name.clone())))
            .or_else(|| self.types.functions.get(&f.name));

        for (i, p) in f.params.iter().enumerate() {
            let pty = sig
                .and_then(|s| s.params.get(i))
                .map(|(_, t, _)| t.clone())
                .unwrap_or(Type::Unknown);
            let is_mut = p.is_mut || matches!(p.self_kind, Some(SelfKind::RefMut));
            self.define_var(p.name.clone(), pty, is_mut, true, None, p.span);
        }

        self.check_block(body, true);
        self.pop_scope();
    }

    fn check_block(&mut self, block: &Block, is_fn_body: bool) {
        let block_id = self.next_block_id;
        self.next_block_id += 1;

        // Precompute Non-Lexical Lifetimes: last statement index each variable is referenced in this block
        let last_uses = compute_last_uses_in_block(block);

        self.push_scope();
        let total_stmts = block.stmts.len();

        for (stmt_idx, stmt) in block.stmts.iter().enumerate() {
            // Expire NLL loans whose holder had its last use BEFORE this statement
            self.loans.retain(|l| match l.expires_after_stmt {
                Some((bid, last)) if bid == block_id && stmt_idx > last => false,
                _ => true,
            });

            match stmt {
                Stmt::Let { pat, init, span, .. } => {
                    let mut borrows_target = None;
                    let mut init_ty = Type::Unknown;
                    if let Some(expr) = init {
                        init_ty = self
                            .types
                            .expr_types
                            .get(&expr.span)
                            .cloned()
                            .unwrap_or(Type::Unknown);

                        // Detect `let r = &x;` or `let r = &mut x;` to create a tracked NLL loan!
                        if let ExprKind::Ref { is_mut, expr: target_expr } = &expr.kind {
                            if let Some(root) = extract_root_var(target_expr) {
                                let holder = pat_single_ident(pat);
                                self.create_borrow(
                                    &root,
                                    holder.clone(),
                                    *is_mut,
                                    expr.span,
                                    holder
                                        .as_ref()
                                        .and_then(|h| last_uses.get(h).copied())
                                        .map(|last| (block_id, last)),
                                );
                                borrows_target = Some(root);
                            } else {
                                self.check_expr(expr, UseContext::Read);
                            }
                        } else {
                            self.check_expr(expr, UseContext::Move);
                            // Propagate borrow origin if copying/moving an existing reference `let r2 = r1;`
                            if let ExprKind::Ident(src) = &expr.kind {
                                if let Some(v) = self.vars.get(src) {
                                    borrows_target = v.borrows_target.clone();
                                }
                            }
                        }
                    }
                    self.bind_pattern_vars(pat, &init_ty, borrows_target, *span);
                }
                Stmt::Expr(e) | Stmt::ExprNoSemi(e) => {
                    self.check_expr(e, UseContext::Read);
                }
                Stmt::Item(_) => {}
            }

            // Expire temporary loans created inside statements
            self.loans.retain(|l| l.holder.is_some());
        }

        // Expire loans before tail expression
        self.loans.retain(|l| match l.expires_after_stmt {
            Some((bid, last)) if bid == block_id && total_stmts > last => false,
            _ => true,
        });

        if let Some(tail) = &block.tail {
            if is_fn_body {
                self.check_return_expr(tail);
            } else {
                self.check_expr(tail, UseContext::Move);
            }
        }

        self.pop_scope();
    }

    fn bind_pattern_vars(
        &mut self,
        pat: &Pattern,
        ty: &Type,
        borrows_target: Option<String>,
        span: Span,
    ) {
        match &pat.kind {
            PatternKind::Ident { is_mut, name } => {
                self.define_var(name.clone(), ty.clone(), *is_mut, false, borrows_target, pat.span);
            }
            PatternKind::Tuple(elems) => {
                for (i, p) in elems.iter().enumerate() {
                    let et = match ty {
                        Type::Tuple(ts) => ts.get(i).cloned().unwrap_or(Type::Unknown),
                        _ => Type::Unknown,
                    };
                    self.bind_pattern_vars(p, &et, None, span);
                }
            }
            PatternKind::TupleStruct { elems, .. } => {
                for p in elems {
                    let et = match ty {
                        Type::Option(i) => i.as_ref().clone(),
                        Type::Result(o, _) => o.as_ref().clone(),
                        _ => Type::Unknown,
                    };
                    self.bind_pattern_vars(p, &et, None, span);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (_, fp) in fields {
                    self.bind_pattern_vars(fp, &Type::Unknown, None, span);
                }
            }
            PatternKind::Or(alts) => {
                if let Some(first) = alts.first() {
                    self.bind_pattern_vars(first, ty, None, span);
                }
            }
            _ => {}
        }
    }

    fn check_return_expr(&mut self, expr: &Expr) {
        // Strict mode: prevent returning reference to a local variable (E0026: dangling borrow!)
        if self.mode == SafetyMode::Strict {
            match &expr.kind {
                ExprKind::Ref { expr: inner, .. } => {
                    if let Some(root) = extract_root_var(inner) {
                        if let Some(v) = self.vars.get(&root) {
                            if !v.is_param {
                                self.diags.push(
                                    Diagnostic::error(
                                        "E0026",
                                        format!(
                                            "cannot return reference to local variable `{}`",
                                            root
                                        ),
                                        expr.span,
                                    )
                                    .with_label("returns a reference to data owned by the current function")
                                    .with_secondary(v.decl_span, format!("`{}` is declared here and dropped on return", root))
                                    .with_help("return the owned value instead of a reference `&T`"),
                                );
                            }
                        }
                    }
                }
                ExprKind::Ident(name) => {
                    if let Some(v) = self.vars.get(name) {
                        if let Some(target) = &v.borrows_target {
                            if let Some(tv) = self.vars.get(target) {
                                if !tv.is_param {
                                    self.diags.push(
                                        Diagnostic::error(
                                            "E0026",
                                            format!(
                                                "cannot return `{}` referencing local variable `{}`",
                                                name, target
                                            ),
                                            expr.span,
                                        )
                                        .with_secondary(tv.decl_span, format!("local `{}` does not live long enough", target))
                                        .with_help("return an owned value or `.clone()` instead"),
                                    );
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        self.check_expr(expr, UseContext::Move);
    }

    fn merge_conditional_moves(
        &mut self,
        saved: HashMap<String, LocalVar>,
        else_branch: Option<&Expr>,
        ctx: UseContext,
    ) {
        let after_then = std::mem::replace(&mut self.vars, saved);
        if let Some(branch) = else_branch {
            self.check_expr(branch, ctx);
        }
        for (name, var) in after_then {
            if matches!(var.state, VarState::Moved(_)) {
                if let Some(current) = self.vars.get_mut(&name) {
                    current.state = var.state;
                }
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr, ctx: UseContext) {
        match &expr.kind {
            ExprKind::Int(_, _)
            | ExprKind::Float(_, _)
            | ExprKind::Bool(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Unit
            | ExprKind::Path(_, _) => {}

            ExprKind::Ident(name) => {
                self.use_variable(name, expr.span, ctx);
            }

            ExprKind::Unary { expr: inner, .. } | ExprKind::Cast { expr: inner, .. } => {
                self.check_expr(inner, UseContext::Read);
            }

            ExprKind::Deref(inner) => {
                self.check_expr(inner, UseContext::Read);
            }

            ExprKind::Ref { is_mut, expr: inner } => {
                if let Some(root) = extract_root_var(inner) {
                    self.create_borrow(&root, None, *is_mut, expr.span, None);
                } else {
                    self.check_expr(inner, UseContext::Read);
                }
            }

            ExprKind::Try(inner) | ExprKind::Await(inner) => {
                self.check_expr(inner, UseContext::Move);
            }

            ExprKind::Binary { left, right, .. } => {
                self.check_expr(left, UseContext::Read);
                self.check_expr(right, UseContext::Read);
            }

            ExprKind::Assign { op, target, value } => {
                // First evaluate RHS
                self.check_expr(value, UseContext::Move);

                if *op == AssignOp::Assign {
                    if let ExprKind::Ident(name) = &target.kind {
                        self.check_not_borrowed_for_mutation(name, target.span);
                        // Re-assigning restores ownership!
                        if let Some(v) = self.vars.get_mut(name) {
                            v.state = VarState::Owned;
                        }
                        return;
                    }
                }
                if let Some(root) = extract_root_var(target) {
                    self.ensure_not_moved(&root, target.span);
                    self.check_not_borrowed_for_mutation(&root, target.span);
                }
                self.check_expr(target, UseContext::Read);
            }

            ExprKind::Call { callee, args } => {
                // Save active loans before call so temporary call-arg borrows check against each other
                // and then expire right after the call!
                let loan_checkpoint = self.loans.len();

                self.check_expr(callee, UseContext::Read);

                // Look up callee signature to know whether each param takes &T / &mut T or by value
                let sig = match &callee.kind {
                    ExprKind::Ident(name) => self.types.functions.get(name),
                    ExprKind::Path(segs, _) if segs.len() == 2 => {
                        self.types.methods.get(&(segs[0].clone(), segs[1].clone()))
                    }
                    _ => None,
                };

                for (i, arg) in args.iter().enumerate() {
                    let param_is_ref = sig
                        .and_then(|s| s.params.get(i))
                        .map_or(false, |(_, t, _)| matches!(t, Type::Ref { .. }));
                    let arg_ctx = if param_is_ref || matches!(arg.kind, ExprKind::Ref { .. }) {
                        UseContext::Read
                    } else {
                        UseContext::Move
                    };
                    self.check_expr(arg, arg_ctx);
                }

                // Expire temporary borrows created solely for this call's arguments
                self.loans.truncate(loan_checkpoint);
            }

            ExprKind::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                let loan_checkpoint = self.loans.len();

                let res = self.types.method_resolutions.get(&expr.span);
                let mutates_receiver = match res.and_then(|r| r.self_kind) {
                    Some(SelfKind::RefMut) => true,
                    Some(SelfKind::Ref) => false,
                    Some(SelfKind::Value) => false,
                    None => matches!(
                        method.as_str(),
                        "push" | "pop" | "clear" | "reverse" | "sort" | "remove" | "swap_remove"
                            | "insert" | "set" | "push_str" | "Destroy" | "Disconnect" | "SetAttribute"
                    ),
                };
                let moves_receiver = matches!(
                    res.and_then(|r| r.self_kind),
                    Some(SelfKind::Value)
                ) || method == "into_iter";

                if let Some(root) = extract_root_var(receiver) {
                    if moves_receiver {
                        self.use_variable(&root, receiver.span, UseContext::Move);
                    } else if mutates_receiver {
                        self.ensure_not_moved(&root, receiver.span);
                        self.create_borrow(&root, None, true, receiver.span, None);
                    } else {
                        self.ensure_not_moved(&root, receiver.span);
                        self.create_borrow(&root, None, false, receiver.span, None);
                    }
                } else {
                    self.check_expr(receiver, UseContext::Read);
                }

                for arg in args {
                    // Built-in `push` / `insert` / `set` moves its element argument into the container
                    let arg_ctx = if matches!(method.as_str(), "push" | "insert" | "set") {
                        UseContext::Move
                    } else {
                        UseContext::Read
                    };
                    self.check_expr(arg, arg_ctx);
                }

                self.loans.truncate(loan_checkpoint);
            }

            ExprKind::Field { expr: obj, .. } | ExprKind::TupleIndex { expr: obj, .. } => {
                self.check_expr(obj, UseContext::Read);
            }

            ExprKind::Index { expr: obj, index } => {
                self.check_expr(obj, UseContext::Read);
                self.check_expr(index, UseContext::Read);
            }

            ExprKind::Tuple(elems) | ExprKind::Array(elems) => {
                for e in elems {
                    self.check_expr(e, UseContext::Move);
                }
            }

            ExprKind::ArrayRepeat { value, count } => {
                self.check_expr(value, UseContext::Read);
                self.check_expr(count, UseContext::Read);
            }

            ExprKind::StructLit { fields, rest, .. } => {
                for (_, fe) in fields {
                    self.check_expr(fe, UseContext::Move);
                }
                if let Some(r) = rest {
                    self.check_expr(r, UseContext::Move);
                }
            }

            ExprKind::Range { start, end, .. } => {
                if let Some(s) = start {
                    self.check_expr(s, UseContext::Read);
                }
                if let Some(e) = end {
                    self.check_expr(e, UseContext::Read);
                }
            }

            ExprKind::Block(b) => self.check_block(b, false),

            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr(cond, UseContext::Read);
                let saved = self.vars.clone();
                self.check_block(then_branch, false);
                self.merge_conditional_moves(saved, else_branch.as_deref(), ctx);
            }

            ExprKind::IfLet {
                pat,
                expr: scrut,
                then_branch,
                else_branch,
            } => {
                let st = self
                    .types
                    .expr_types
                    .get(&scrut.span)
                    .cloned()
                    .unwrap_or(Type::Unknown);
                self.check_expr(scrut, UseContext::Read);
                let saved = self.vars.clone();
                self.push_scope();
                self.bind_pattern_vars(pat, &st, None, pat.span);
                self.check_block(then_branch, false);
                self.pop_scope();
                self.merge_conditional_moves(saved, else_branch.as_deref(), ctx);
            }

            ExprKind::Match { scrutinee, arms } => {
                let st = self
                    .types
                    .expr_types
                    .get(&scrutinee.span)
                    .cloned()
                    .unwrap_or(Type::Unknown);
                self.check_expr(scrutinee, UseContext::Read);
                let saved = self.vars.clone();
                let mut merged_moves: HashMap<String, Span> = HashMap::new();
                for arm in arms {
                    self.vars = saved.clone();
                    self.push_scope();
                    self.bind_pattern_vars(&arm.pat, &st, None, arm.pat.span);
                    if let Some(g) = &arm.guard {
                        self.check_expr(g, UseContext::Read);
                    }
                    self.check_expr(&arm.body, ctx);
                    self.pop_scope();
                    for (k, v) in &self.vars {
                        if let VarState::Moved(sp) = v.state {
                            merged_moves.entry(k.clone()).or_insert(sp);
                        }
                    }
                }
                self.vars = saved;
                for (k, sp) in merged_moves {
                    if let Some(v) = self.vars.get_mut(&k) {
                        v.state = VarState::Moved(sp);
                    }
                }
            }

            ExprKind::Loop { body, .. } => {
                self.loop_depth_stack.push(self.scope_depth());
                self.check_block(body, false);
                self.loop_depth_stack.pop();
            }

            ExprKind::While { cond, body, .. } => {
                self.check_expr(cond, UseContext::Read);
                self.loop_depth_stack.push(self.scope_depth());
                self.check_block(body, false);
                self.loop_depth_stack.pop();
            }

            ExprKind::WhileLet {
                pat,
                expr: scrut,
                body,
                ..
            } => {
                let st = self
                    .types
                    .expr_types
                    .get(&scrut.span)
                    .cloned()
                    .unwrap_or(Type::Unknown);
                self.check_expr(scrut, UseContext::Read);
                self.loop_depth_stack.push(self.scope_depth());
                self.push_scope();
                self.bind_pattern_vars(pat, &st, None, pat.span);
                self.check_block(body, false);
                self.pop_scope();
                self.loop_depth_stack.pop();
            }

            ExprKind::For {
                pat, iter, body, ..
            } => {
                let it = self
                    .types
                    .expr_types
                    .get(&iter.span)
                    .cloned()
                    .unwrap_or(Type::Unknown);
                // Iterating over a Vec by value moves it unless `.iter()` or `&vec` is used
                let iter_ctx = match &iter.kind {
                    ExprKind::Range { .. }
                    | ExprKind::Ref { .. }
                    | ExprKind::MethodCall { .. } => UseContext::Read,
                    _ => UseContext::Move,
                };
                self.check_expr(iter, iter_ctx);
                let elem_ty = match it.deref_all() {
                    Type::Range(e) | Type::Vec(e) | Type::Array(e, _) | Type::BufferVec(e) | Type::Iterator(e) => {
                        e.as_ref().clone()
                    }
                    _ => Type::Unknown,
                };
                self.loop_depth_stack.push(self.scope_depth());
                self.push_scope();
                self.bind_pattern_vars(pat, &elem_ty, None, pat.span);
                self.check_block(body, false);
                self.pop_scope();
                self.loop_depth_stack.pop();
            }

            ExprKind::Break { value, .. } => {
                if let Some(v) = value {
                    self.check_expr(v, UseContext::Move);
                }
            }
            ExprKind::Continue { .. } => {}
            ExprKind::Return(val) => {
                if let Some(v) = val {
                    self.check_return_expr(v);
                }
            }
            ExprKind::Closure { params, body, .. } => {
                self.push_scope();
                for (p, _) in params {
                    self.define_var(p.clone(), Type::Unknown, false, true, None, expr.span);
                }
                self.check_expr(body, UseContext::Read);
                self.pop_scope();
            }
            ExprKind::MacroCall { name, args, .. } => {
                let arg_ctx = if name == "vec" || name == "dbg" {
                    UseContext::Move
                } else {
                    UseContext::Read
                };
                for a in args {
                    self.check_expr(a, arg_ctx);
                }
            }
        }
    }

    fn ensure_not_moved(&mut self, name: &str, span: Span) -> bool {
        if let Some(v) = self.vars.get(name) {
            if let VarState::Moved(moved_at) = v.state {
                self.diags.push(
                    Diagnostic::error(
                        "E0020",
                        format!("use of moved value: `{}`", name),
                        span,
                    )
                    .with_label("value used here after move")
                    .with_secondary(moved_at, format!("`{}` was moved here", name))
                    .with_note(format!(
                        "move occurs because `{}` has type `{}`, which does not implement `Copy`",
                        name, v.ty
                    ))
                    .with_help(format!(
                        "consider borrowing (`&{}`), cloning (`{}.clone()`), or using `--safety=easy`",
                        name, name
                    )),
                );
                return false;
            }
        }
        true
    }

    fn use_variable(&mut self, name: &str, span: Span, ctx: UseContext) {
        if !self.ensure_not_moved(name, span) {
            return;
        }
        if ctx == UseContext::Move {
            let Some(var) = self.vars.get(name).cloned() else {
                return;
            };
            if var.ty.is_copy(&self.types.copy_types) {
                return;
            }
            // Check strict mode: cannot move while borrowed!
            if self.mode == SafetyMode::Strict {
                if let Some(loan) = self.loans.iter().find(|l| l.target == name) {
                    self.diags.push(
                        Diagnostic::error(
                            "E0025",
                            format!("cannot move out of `{}` because it is borrowed", name),
                            span,
                        )
                        .with_label("move out of borrowed value occurs here")
                        .with_secondary(loan.span, format!("borrow of `{}` occurs here", name))
                        .with_help(format!("clone `{}` or finish using the borrow before moving", name)),
                    );
                    return;
                }
            }
            // Check move of outer variable inside a loop!
            if let Some(&loop_entry_depth) = self.loop_depth_stack.last() {
                if var.scope_depth <= loop_entry_depth {
                    self.diags.push(
                        Diagnostic::error(
                            "E0020",
                            format!(
                                "value `{}` moved in previous iteration of loop",
                                name
                            ),
                            span,
                        )
                        .with_label("value moved here, in each loop iteration")
                        .with_help(format!(
                            "borrow `&{}` or call `{}.clone()` inside the loop",
                            name, name
                        )),
                    );
                }
            }
            if let Some(v) = self.vars.get_mut(name) {
                v.state = VarState::Moved(span);
            }
            self.moved_vars_per_fn
                .entry(self.current_fn_name.clone())
                .or_default()
                .insert(name.to_string());
        }
    }

    fn create_borrow(
        &mut self,
        target: &str,
        holder: Option<String>,
        is_mut: bool,
        span: Span,
        expires_after_stmt: Option<(usize, usize)>,
    ) {
        if !self.ensure_not_moved(target, span) {
            return;
        }
        if self.mode != SafetyMode::Strict {
            return;
        }

        // Check target mutability for &mut
        if is_mut {
            if let Some(v) = self.vars.get(target) {
                let already_ref_mut = matches!(v.ty, Type::Ref { is_mut: true, .. });
                if !v.is_mut && !already_ref_mut {
                    self.diags.push(
                        Diagnostic::error(
                            "E0027",
                            format!("cannot borrow `{}` as mutable, as it is not declared as mutable", target),
                            span,
                        )
                        .with_secondary(v.decl_span, format!("help: consider changing this to `let mut {}`", target)),
                    );
                }
            }
        }

        // Aliasing XOR Mutability!
        for existing in &self.loans {
            if existing.target != target {
                continue;
            }
            match (existing.is_mut, is_mut) {
                (false, true) => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0021",
                            format!(
                                "cannot borrow `{}` as mutable because it is also borrowed as immutable",
                                target
                            ),
                            span,
                        )
                        .with_label("mutable borrow occurs here")
                        .with_secondary(existing.span, format!("immutable borrow of `{}` occurs here", target))
                        .with_help("finish using the immutable reference before mutably borrowing"),
                    );
                    return;
                }
                (true, true) => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0022",
                            format!("cannot borrow `{}` as mutable more than once at a time", target),
                            span,
                        )
                        .with_label("second mutable borrow occurs here")
                        .with_secondary(existing.span, format!("first mutable borrow of `{}` occurs here", target))
                        .with_help("only one `&mut` reference may be active at a time"),
                    );
                    return;
                }
                (true, false) => {
                    self.diags.push(
                        Diagnostic::error(
                            "E0023",
                            format!(
                                "cannot borrow `{}` as immutable because it is also borrowed as mutable",
                                target
                            ),
                            span,
                        )
                        .with_label("immutable borrow occurs here")
                        .with_secondary(existing.span, format!("mutable borrow of `{}` occurs here", target))
                        .with_help("finish using the `&mut` reference before creating `&`"),
                    );
                    return;
                }
                (false, false) => {
                    // Multiple shared `&T` borrows are allowed!
                }
            }
        }

        self.loans.push(ActiveLoan {
            target: target.to_string(),
            holder,
            is_mut,
            span,
            expires_after_stmt,
            scope_depth: self.scope_depth(),
        });
    }

    fn check_not_borrowed_for_mutation(&mut self, target: &str, span: Span) {
        if self.mode != SafetyMode::Strict {
            return;
        }
        if let Some(loan) = self.loans.iter().find(|l| l.target == target) {
            let kind = if loan.is_mut { "mutably" } else { "immutably" };
            self.diags.push(
                Diagnostic::error(
                    "E0024",
                    format!("cannot mutate `{}` because it is currently {} borrowed", target, kind),
                    span,
                )
                .with_label("mutation occurs here")
                .with_secondary(loan.span, format!("borrow of `{}` occurs here", target))
                .with_help("finish using the active reference before mutating the variable directly"),
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UseContext {
    Read,
    Move,
}

fn extract_root_var(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(n) => Some(n.clone()),
        ExprKind::Field { expr: inner, .. }
        | ExprKind::TupleIndex { expr: inner, .. }
        | ExprKind::Index { expr: inner, .. }
        | ExprKind::Deref(inner) => extract_root_var(inner),
        _ => None,
    }
}

fn pat_single_ident(pat: &Pattern) -> Option<String> {
    match &pat.kind {
        PatternKind::Ident { name, .. } => Some(name.clone()),
        _ => None,
    }
}

fn compute_last_uses_in_block(block: &Block) -> HashMap<String, usize> {
    let mut last = HashMap::new();
    for (idx, stmt) in block.stmts.iter().enumerate() {
        let mut names = HashSet::new();
        match stmt {
            Stmt::Let { init: Some(e), .. } => collect_idents_in_expr(e, &mut names),
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => collect_idents_in_expr(e, &mut names),
            _ => {}
        }
        for n in names {
            last.insert(n, idx);
        }
    }
    if let Some(tail) = &block.tail {
        let mut names = HashSet::new();
        collect_idents_in_expr(tail, &mut names);
        for n in names {
            last.insert(n, block.stmts.len());
        }
    }
    last
}

pub(crate) fn collect_idents_in_expr(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Ident(n) => {
            out.insert(n.clone());
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::Ref { expr: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::Try(e)
        | ExprKind::Await(e)
        | ExprKind::Field { expr: e, .. }
        | ExprKind::TupleIndex { expr: e, .. } => collect_idents_in_expr(e, out),
        ExprKind::Binary { left, right, .. }
        | ExprKind::Assign { target: left, value: right, .. }
        | ExprKind::Index { expr: left, index: right }
        | ExprKind::ArrayRepeat { value: left, count: right } => {
            collect_idents_in_expr(left, out);
            collect_idents_in_expr(right, out);
        }
        ExprKind::Call { callee, args } => {
            collect_idents_in_expr(callee, out);
            for a in args {
                collect_idents_in_expr(a, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_idents_in_expr(receiver, out);
            for a in args {
                collect_idents_in_expr(a, out);
            }
        }
        ExprKind::Tuple(es) | ExprKind::Array(es) | ExprKind::MacroCall { args: es, .. } => {
            for e in es {
                collect_idents_in_expr(e, out);
            }
        }
        ExprKind::StructLit { fields, rest, .. } => {
            for (_, e) in fields {
                collect_idents_in_expr(e, out);
            }
            if let Some(r) = rest {
                collect_idents_in_expr(r, out);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_idents_in_expr(s, out);
            }
            if let Some(e) = end {
                collect_idents_in_expr(e, out);
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b, .. } => collect_idents_in_block(b, out),
        ExprKind::If { cond, then_branch, else_branch } => {
            collect_idents_in_expr(cond, out);
            collect_idents_in_block(then_branch, out);
            if let Some(eb) = else_branch {
                collect_idents_in_expr(eb, out);
            }
        }
        ExprKind::IfLet { expr: e, then_branch, else_branch, .. } => {
            collect_idents_in_expr(e, out);
            collect_idents_in_block(then_branch, out);
            if let Some(eb) = else_branch {
                collect_idents_in_expr(eb, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_idents_in_expr(scrutinee, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_idents_in_expr(g, out);
                }
                collect_idents_in_expr(&a.body, out);
            }
        }
        ExprKind::While { cond, body, .. } => {
            collect_idents_in_expr(cond, out);
            collect_idents_in_block(body, out);
        }
        ExprKind::WhileLet { expr: e, body, .. } | ExprKind::For { iter: e, body, .. } => {
            collect_idents_in_expr(e, out);
            collect_idents_in_block(body, out);
        }
        ExprKind::Break { value: Some(v), .. } | ExprKind::Return(Some(v)) => {
            collect_idents_in_expr(v, out);
        }
        ExprKind::Closure { body, .. } => collect_idents_in_expr(body, out),
        _ => {}
    }
}

fn collect_idents_in_block(block: &Block, out: &mut HashSet<String>) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { init: Some(e), .. } => collect_idents_in_expr(e, out),
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => collect_idents_in_expr(e, out),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_idents_in_expr(tail, out);
    }
}
