use std::collections::HashMap;

use crate::ast::*;
use crate::types::{PackedPrim, Type};

use super::{
    escape_field, escape_ident, format_byte_offset, format_hoisted_offset, format_minus_one,
    is_simple_inline_expr, quote_luau_string, LuauCodegen,
};

impl<'a> LuauCodegen<'a> {
    pub(crate) fn emit_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Let { pat, ty, init, .. } => {
                let mut init_ty = init
                    .as_ref()
                    .and_then(|e| self.types.expr_types.get(&e.span))
                    .cloned()
                    .unwrap_or(Type::Unknown)
                    .substitute(&self.current_subst);
                if let Some(ann) = ty {
                    let ann_resolved = self.resolve_type_expr_simple(ann, &self.current_subst);
                    if ann_resolved != Type::Unknown {
                        init_ty = ann_resolved;
                    }
                }

                if let PatternKind::Ident { name, .. } = &pat.kind {
                    let lname = escape_ident(name);
                    if let Some(expr) = init {
                        if let Some(plan) = self.opt.fused_iters.get(&expr.span).cloned() {
                            self.emit_fused_iter(&plan, Some(&lname), &init_ty);
                            self.register_drop_if_needed(name, &init_ty);
                            return;
                        }
                        if matches!(
                            expr.kind,
                            ExprKind::Match { .. } | ExprKind::Block(_) | ExprKind::Loop { .. }
                        ) {
                            let t_ann = self.luau_type(&init_ty);
                            self.emit_temp_decl(&lname, Some(&t_ann));
                            self.emit_expr_into_target(expr, &lname);
                            self.register_drop_if_needed(name, &init_ty);
                            return;
                        }
                        let val = self.emit_expr(expr);
                        let t_ann = self.luau_type(&init_ty);
                        if t_ann != "()" && t_ann != "any" {
                            self.writeln(&format!("local {}: {} = {}", lname, t_ann, val));
                        } else {
                            self.writeln(&format!("local {} = {}", lname, val));
                        }
                        self.register_drop_if_needed(name, &init_ty);
                    } else {
                        self.writeln(&format!("local {}", lname));
                    }
                } else if let Some(expr) = init {
                    let val = self.emit_expr(expr);
                    let tmp = self.fresh_tmp("pat");
                    self.writeln(&format!("local {} = {}", tmp, val));
                    self.emit_pattern_bindings(pat, &tmp, true);
                }
            }
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => self.emit_expr_as_stmt(e),
            Stmt::Item(item) => {
                if let Item::Fn(f) = item.as_ref() {
                    self.emit_function(f, None, &HashMap::new());
                }
            }
        }
    }

    pub(crate) fn emit_expr_as_stmt(&mut self, expr: &Expr) {
        if let Some(plan) = self.opt.fused_iters.get(&expr.span).cloned() {
            let ty = self
                .types
                .expr_types
                .get(&expr.span)
                .cloned()
                .unwrap_or(Type::Unit);
            self.emit_fused_iter(&plan, None, &ty);
            return;
        }
        match &expr.kind {
            ExprKind::Assign { op, target, value } => self.emit_assign(*op, target, value),
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => self.emit_if_stmt(cond, then_branch, else_branch.as_deref(), None),
            ExprKind::IfLet {
                pat,
                expr: scrut,
                then_branch,
                else_branch,
            } => self.emit_if_let_stmt(pat, scrut, then_branch, else_branch.as_deref(), None),
            ExprKind::Match { scrutinee, arms } => self.emit_match_stmt(scrutinee, arms, None),
            ExprKind::Loop { label, body } => self.emit_loop_stmt(label.as_deref(), body, None),
            ExprKind::While { label, cond, body } => {
                self.emit_while_stmt(label.as_deref(), cond, body);
            }
            ExprKind::WhileLet {
                label,
                pat,
                expr: scrut,
                body,
            } => self.emit_while_let_stmt(label.as_deref(), pat, scrut, body),
            ExprKind::For {
                label,
                pat,
                iter,
                body,
            } => self.emit_for_stmt(expr.span, label.as_deref(), pat, iter, body),
            ExprKind::Block(b) => {
                self.writeln("do");
                self.indent += 1;
                self.emit_block_body(b, None);
                self.indent -= 1;
                self.writeln("end");
            }
            ExprKind::Return(val) => {
                if let Some(v) = val {
                    let e = self.emit_expr(v);
                    if self.has_any_drops() {
                        let tmp = self.fresh_tmp("ret");
                        self.writeln(&format!("local {} = {}", tmp, e));
                        self.emit_all_drops();
                        self.writeln(&format!("return {}", tmp));
                    } else {
                        self.writeln(&format!("return {}", e));
                    }
                } else {
                    self.emit_all_drops();
                    self.writeln("return");
                }
            }
            ExprKind::Break { label, value } => {
                if let Some(v) = value {
                    let e = self.emit_expr(v);
                    if let Some(Some(target)) = self.loop_result_var.last() {
                        let t = target.clone();
                        self.writeln(&format!("{} = {}", t, e));
                    }
                }
                if let Some(lbl) = label {
                    if let Some((_, Some(flag))) = self
                        .loop_labels
                        .iter()
                        .rev()
                        .find(|(l, _)| l.as_deref() == Some(lbl.as_str()))
                    {
                        let fl = flag.clone();
                        self.writeln(&format!("{} = true", fl));
                    }
                }
                self.writeln("break");
            }
            ExprKind::Continue { .. } => self.writeln("continue"),
            ExprKind::MacroCall { name, args, .. } => {
                if matches!(
                    name.as_str(),
                    "println"
                        | "print"
                        | "eprintln"
                        | "assert"
                        | "assert_eq"
                        | "assert_ne"
                        | "panic"
                        | "todo"
                        | "unreachable"
                ) {
                    self.emit_macro_stmt(name, args);
                    return;
                }
                let code = self.emit_expr(expr);
                self.writeln(&format!("local _ = {}", code));
            }
            ExprKind::MethodCall { .. } | ExprKind::Call { .. } => {
                let code = self.emit_expr(expr);
                if !code.is_empty() && code != "nil" {
                    if is_valid_luau_call_stmt(&code) {
                        self.writeln(&code);
                    } else {
                        self.writeln(&format!("local _ = {}", code));
                    }
                }
            }
            ExprKind::Try(inner) => {
                let _ = self.emit_try_expr(inner, expr.span);
            }
            ExprKind::Await(inner) => {
                let ity = self.expr_type(inner).unwrap_or(Type::Unknown);
                let val = self.emit_expr(inner);
                match ity.deref_all() {
                    Type::TaskHandle(_) => {
                        self.prelude.async_await = true;
                        self.writeln(&format!("_rs_await({})", val));
                    }
                    _ => {
                        if is_valid_luau_call_stmt(&val) {
                            self.writeln(&val);
                        } else {
                            self.writeln(&format!("local _ = {}", val));
                        }
                    }
                }
            }
            _ => {
                let code = self.emit_expr(expr);
                if !code.is_empty() && code != "nil" {
                    self.writeln(&format!("local _ = {}", code));
                }
            }
        }
    }

    pub(crate) fn emit_expr_into_target(&mut self, expr: &Expr, target: &str) {
        if let Some(plan) = self.opt.fused_iters.get(&expr.span).cloned() {
            let ty = self
                .types
                .expr_types
                .get(&expr.span)
                .cloned()
                .unwrap_or(Type::Unknown);
            self.emit_fused_iter(&plan, Some(target), &ty);
            return;
        }
        match &expr.kind {
            ExprKind::Block(b) => {
                self.writeln("do");
                self.indent += 1;
                self.emit_block_body(b, Some(target));
                self.indent -= 1;
                self.writeln("end");
            }
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => self.emit_if_stmt(cond, then_branch, else_branch.as_deref(), Some(target)),
            ExprKind::IfLet {
                pat,
                expr: scrut,
                then_branch,
                else_branch,
            } => self.emit_if_let_stmt(pat, scrut, then_branch, else_branch.as_deref(), Some(target)),
            ExprKind::Match { scrutinee, arms } => self.emit_match_stmt(scrutinee, arms, Some(target)),
            ExprKind::Loop { label, body } => self.emit_loop_stmt(label.as_deref(), body, Some(target)),
            ExprKind::Return(_) | ExprKind::Break { .. } | ExprKind::Continue { .. } => {
                self.emit_expr_as_stmt(expr);
            }
            _ => {
                let v = self.emit_expr(expr);
                self.writeln(&format!("{} = {}", target, v));
            }
        }
    }

    // ==================== ASSIGNMENTS (with hoisted BufferVec support!) ====================

    pub(crate) fn emit_assign(&mut self, op: AssignOp, target: &Expr, value: &Expr) {
        let mut target = target;
        while let ExprKind::Deref(inner) = &target.kind {
            target = inner;
        }
        let ty = self.expr_type(target).unwrap_or(Type::Unknown);
        let ty = ty.deref_all();
        let scoped = match &target.kind {
            ExprKind::Ident(_) => false,
            ExprKind::Field { expr, .. } | ExprKind::TupleIndex { expr, .. } => match &expr.kind {
                ExprKind::Ident(_) => false,
                ExprKind::Index { expr: bv, .. } if is_direct_index(expr) => {
                    !self.expr_type(bv).is_some_and(|t| matches!(t.deref_all(), Type::BufferVec(_)))
                }
                _ => true,
            },
            _ => !is_direct_index(target),
        };
        if scoped {
            self.writeln("do");
            self.indent += 1;
        }
        let mut rhs = self.emit_expr_prec(value, assign_rhs_prec(op));
        if scoped && !matches!(value.kind, ExprKind::Int(..) | ExprKind::Float(..) | ExprKind::Bool(_)) {
            let tmp = self.fresh_tmp("rhs");
            self.writeln(&format!("local {} = {}", tmp, rhs));
            rhs = tmp;
        }
        let packed_element = match (&target.kind, ty) {
            (ExprKind::Index { expr, index }, Type::Struct(name, _))
                if op == AssignOp::Assign
                    && self.expr_type(expr).is_some_and(|t| matches!(t.deref_all(), Type::BufferVec(_))) =>
            {
                self.types.packed_layouts.get(name).map(|layout| (expr, index, layout.stride))
            }
            _ => None,
        };
        if let Some((expr, index, stride)) = packed_element {
            let bv = self.emit_place_part(expr);
            let idx = self.emit_place_part(index);
            let off = format_byte_offset(index, &idx, stride, 0);
            self.writeln(&format!("buffer.copy({}.buf, {}, {}, 0, {})", bv, off, rhs, stride));
        } else if let Some((prim, buf, off)) = self.emit_buffer_place(target) {
            let new_val = if op == AssignOp::Assign {
                if prim == PackedPrim::Bool {
                    format!("if {} then 1 else 0", rhs)
                } else {
                    rhs
                }
            } else {
                let cur = format!("{}({}, {})", prim.luau_read_fn(), buf, off);
                combine_assign_op(op, &cur, &rhs, ty)
            };
            self.writeln(&format!("{}({}, {}, {})", prim.luau_write_fn(), buf, off, new_val));
        } else {
            let lhs = self.emit_assignment_place(target);
            match op {
                AssignOp::Assign => self.writeln(&format!("{} = {}", lhs, rhs)),
                AssignOp::AddAssign => self.writeln(&format!("{} += {}", lhs, rhs)),
                AssignOp::SubAssign => self.writeln(&format!("{} -= {}", lhs, rhs)),
                AssignOp::MulAssign => self.writeln(&format!("{} *= {}", lhs, rhs)),
                AssignOp::DivAssign if !ty.is_int() => self.writeln(&format!("{} /= {}", lhs, rhs)),
                _ => self.writeln(&format!("{} = {}", lhs, combine_assign_op(op, &lhs, &rhs, ty))),
            }
        }
        if scoped {
            self.indent -= 1;
            self.writeln("end");
        }
    }

    fn emit_place_part(&mut self, expr: &Expr) -> String {
        let code = self.emit_expr(expr);
        if matches!(expr.kind, ExprKind::Ident(_) | ExprKind::Int(..)) {
            return code;
        }
        let tmp = self.fresh_tmp("place");
        self.writeln(&format!("local {} = {}", tmp, code));
        tmp
    }

    fn emit_assignment_place(&mut self, target: &Expr) -> String {
        match &target.kind {
            ExprKind::Index { expr, index } => {
                let obj = self.emit_place_part(expr);
                let idx = self.emit_place_part(index);
                if self.expr_type(expr).is_some_and(|t| matches!(t.deref_all(), Type::HashMap(..))) {
                    format!("{}[{}]", obj, idx)
                } else {
                    format!("{}[{}]", obj, super::expr::format_plus_one(index, &idx))
                }
            }
            ExprKind::Field { expr, field } => {
                format!("{}.{}", self.emit_place_part(expr), escape_field(field))
            }
            ExprKind::TupleIndex { expr, index } => {
                format!("{}._{}", self.emit_place_part(expr), index)
            }
            _ => self.emit_expr(target),
        }
    }

    fn emit_buffer_place(&mut self, target: &Expr) -> Option<(PackedPrim, String, String)> {
        let (bv, index, prim, stride, offset) = match &target.kind {
            ExprKind::Field { expr: obj, field } => {
                let packed = match &obj.kind {
                    ExprKind::Index { expr: bv, index } => self.lookup_bufvec_packed_field(bv, field)
                        .map(|(layout, pf)| (bv, index, layout.stride, pf)),
                    _ => None,
                };
                let Some((bv, index, stride, pf)) = packed else {
                    let (_, pf) = self.lookup_packed_field(obj, field)?;
                    return Some((pf.prim, self.emit_place_part(obj), pf.offset.to_string()));
                };
                if let Some(hoist) = self.find_active_hoist(bv, index) {
                    let off = format_hoisted_offset(&hoist.off_local, pf.offset);
                    return Some((pf.prim, hoist.buf_local.clone(), off));
                }
                (bv, index, pf.prim, stride, pf.offset)
            }
            ExprKind::Index { expr: bv, index } => {
                let ty = self.expr_type(bv)?;
                let Type::BufferVec(elem) = ty.deref_all() else { return None };
                let prim = PackedPrim::from_type(elem)?;
                (bv, index, prim, prim.size_align().0, 0)
            }
            _ => return None,
        };
        let buf = format!("{}.buf", self.emit_place_part(bv));
        let idx = self.emit_place_part(index);
        Some((prim, buf, format_byte_offset(index, &idx, stride, offset)))
    }

    // ==================== CONTROL FLOW & MATCH ====================

    pub(crate) fn emit_if_stmt(
        &mut self,
        cond: &Expr,
        then_branch: &Block,
        else_branch: Option<&Expr>,
        target: Option<&str>,
    ) {
        let c = self.emit_expr(cond);
        self.writeln(&format!("if {} then", c));
        self.indent += 1;
        self.emit_block_body(then_branch, target);
        self.indent -= 1;
        if let Some(eb) = else_branch {
            self.writeln("else");
            self.indent += 1;
            match &eb.kind {
                ExprKind::Block(b) => self.emit_block_body(b, target),
                _ => {
                    if let Some(t) = target {
                        self.emit_expr_into_target(eb, t);
                    } else {
                        self.emit_expr_as_stmt(eb);
                    }
                }
            }
            self.indent -= 1;
        }
        self.writeln("end");
    }

    pub(crate) fn emit_if_let_stmt(
        &mut self,
        pat: &Pattern,
        scrut: &Expr,
        then_branch: &Block,
        else_branch: Option<&Expr>,
        target: Option<&str>,
    ) {
        let sv = self.emit_expr(scrut);
        let tmp = self.fresh_tmp("scrut");
        self.writeln(&format!("local {} = {}", tmp, sv));
        let cond = self.pattern_condition(pat, &tmp);
        self.writeln(&format!("if {} then", cond));
        self.indent += 1;
        self.emit_pattern_bindings(pat, &tmp, true);
        self.emit_block_body(then_branch, target);
        self.indent -= 1;
        if let Some(eb) = else_branch {
            self.writeln("else");
            self.indent += 1;
            match &eb.kind {
                ExprKind::Block(b) => self.emit_block_body(b, target),
                _ => {
                    if let Some(t) = target {
                        self.emit_expr_into_target(eb, t);
                    } else {
                        self.emit_expr_as_stmt(eb);
                    }
                }
            }
            self.indent -= 1;
        }
        self.writeln("end");
    }

    pub(crate) fn emit_match_stmt(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        target: Option<&str>,
    ) {
        let sv = self.emit_expr(scrutinee);
        let tmp = self.fresh_tmp("m");
        self.writeln(&format!("local {} = {}", tmp, sv));

        let has_guards = arms.iter().any(|a| a.guard.is_some());
        if !has_guards {
            for (i, arm) in arms.iter().enumerate() {
                let cond = self.pattern_condition(&arm.pat, &tmp);
                if i == 0 {
                    self.writeln(&format!("if {} then", cond));
                } else if cond == "true" {
                    self.writeln("else");
                } else {
                    self.writeln(&format!("elseif {} then", cond));
                }
                self.indent += 1;
                self.emit_pattern_bindings(&arm.pat, &tmp, true);
                if let Some(t) = target {
                    self.emit_expr_into_target(&arm.body, t);
                } else {
                    self.emit_expr_as_stmt(&arm.body);
                }
                self.indent -= 1;
            }
            self.writeln("end");
        } else {
            let matched = self.fresh_tmp("matched");
            self.writeln(&format!("local {}: boolean = false", matched));
            for arm in arms {
                let cond = self.pattern_condition(&arm.pat, &tmp);
                if cond == "true" {
                    self.writeln(&format!("if not {} then", matched));
                } else {
                    self.writeln(&format!("if not {} and ({}) then", matched, cond));
                }
                self.indent += 1;
                self.emit_pattern_bindings(&arm.pat, &tmp, true);
                if let Some(guard) = &arm.guard {
                    let gcond = self.emit_expr(guard);
                    self.writeln(&format!("if {} then", gcond));
                    self.indent += 1;
                    self.writeln(&format!("{} = true", matched));
                    if let Some(t) = target {
                        self.emit_expr_into_target(&arm.body, t);
                    } else {
                        self.emit_expr_as_stmt(&arm.body);
                    }
                    self.indent -= 1;
                    self.writeln("end");
                } else {
                    self.writeln(&format!("{} = true", matched));
                    if let Some(t) = target {
                        self.emit_expr_into_target(&arm.body, t);
                    } else {
                        self.emit_expr_as_stmt(&arm.body);
                    }
                }
                self.indent -= 1;
                self.writeln("end");
            }
        }
    }

    pub(crate) fn pattern_condition(&mut self, pat: &Pattern, var: &str) -> String {
        match &pat.kind {
            PatternKind::Wildcard | PatternKind::Ident { .. } => "true".to_string(),
            PatternKind::Int(v) => format!("{} == {}", var, v),
            PatternKind::Float(v) => format!("{} == {}", var, v),
            PatternKind::Bool(b) => format!("{} == {}", var, b),
            PatternKind::Str(s) => format!("{} == {}", var, quote_luau_string(s)),
            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                if *inclusive {
                    format!("{} >= {} and {} <= {}", var, start, var, end)
                } else {
                    format!("{} >= {} and {} < {}", var, start, var, end)
                }
            }
            PatternKind::Path(path) => {
                let tag = path.last().map(|s| s.as_str()).unwrap_or("");
                format!("{}._tag == \"{}\"", var, tag)
            }
            PatternKind::TupleStruct { path, elems } => {
                let tag = path.last().map(|s| s.as_str()).unwrap_or("");
                let mut conds = Vec::new();
                let is_enum_or_builtin =
                    path.len() > 1 || matches!(tag, "Some" | "None" | "Ok" | "Err");
                if is_enum_or_builtin {
                    conds.push(format!("{}._tag == \"{}\"", var, tag));
                }
                for (i, ep) in elems.iter().enumerate() {
                    let c = self.pattern_condition(ep, &format!("{}._{}", var, i));
                    if c != "true" {
                        conds.push(c);
                    }
                }
                if conds.is_empty() { "true".into() } else { conds.join(" and ") }
            }
            PatternKind::Struct { path, fields, .. } => {
                let mut conds = Vec::new();
                if path.len() >= 2 {
                    let tag = path.last().map(|s| s.as_str()).unwrap_or("");
                    conds.push(format!("{}._tag == \"{}\"", var, tag));
                }
                for (fnm, fp) in fields {
                    let c = self.pattern_condition(fp, &format!("{}.{}", var, escape_field(fnm)));
                    if c != "true" {
                        conds.push(c);
                    }
                }
                if conds.is_empty() { "true".into() } else { conds.join(" and ") }
            }
            PatternKind::Tuple(elems) => {
                let mut conds = Vec::new();
                for (i, ep) in elems.iter().enumerate() {
                    let c = self.pattern_condition(ep, &format!("{}._{}", var, i));
                    if c != "true" {
                        conds.push(c);
                    }
                }
                if conds.is_empty() { "true".into() } else { conds.join(" and ") }
            }
            PatternKind::Or(alts) => {
                let cs: Vec<String> = alts.iter().map(|a| self.pattern_condition(a, var)).collect();
                format!("({})", cs.join(" or "))
            }
        }
    }

    pub(crate) fn emit_pattern_bindings(
        &mut self,
        pat: &Pattern,
        var: &str,
        declare_local: bool,
    ) {
        let prefix = if declare_local { "local " } else { "" };
        match &pat.kind {
            PatternKind::Ident { name, .. } => {
                if name != "_" {
                    self.writeln(&format!("{}{} = {}", prefix, escape_ident(name), var));
                }
            }
            PatternKind::Tuple(elems) | PatternKind::TupleStruct { elems, .. } => {
                for (i, ep) in elems.iter().enumerate() {
                    self.emit_pattern_bindings(ep, &format!("{}._{}", var, i), declare_local);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (fnm, fp) in fields {
                    self.emit_pattern_bindings(
                        fp,
                        &format!("{}.{}", var, escape_field(fnm)),
                        declare_local,
                    );
                }
            }
            _ => {}
        }
    }

    pub(crate) fn emit_loop_stmt(
        &mut self,
        label: Option<&str>,
        body: &Block,
        target: Option<&str>,
    ) {
        let flag = label.map(|l| {
            let f = self.fresh_tmp(&format!("brk_{}", l));
            self.writeln(&format!("local {}: boolean = false", f));
            f
        });
        self.loop_result_var.push(target.map(|s| s.to_string()));
        self.loop_labels
            .push((label.map(|s| s.to_string()), flag.clone()));

        self.writeln("while true do");
        self.indent += 1;
        self.emit_block_body(body, None);
        self.indent -= 1;
        self.writeln("end");

        self.loop_labels.pop();
        self.loop_result_var.pop();
        self.propagate_outer_break_checks();
    }

    pub(crate) fn emit_while_stmt(&mut self, label: Option<&str>, cond: &Expr, body: &Block) {
        let flag = label.map(|l| {
            let f = self.fresh_tmp(&format!("brk_{}", l));
            self.writeln(&format!("local {}: boolean = false", f));
            f
        });
        self.loop_result_var.push(None);
        self.loop_labels.push((label.map(|s| s.to_string()), flag));

        if is_simple_inline_expr(cond) {
            let c = self.emit_expr(cond);
            self.writeln(&format!("while {} do", c));
            self.indent += 1;
            self.emit_block_body(body, None);
            self.indent -= 1;
            self.writeln("end");
        } else {
            self.writeln("while true do");
            self.indent += 1;
            let neg = self.emit_negated_cond(cond);
            self.writeln(&format!("if {} then break end", neg));
            self.emit_block_body(body, None);
            self.indent -= 1;
            self.writeln("end");
        }

        self.loop_labels.pop();
        self.loop_result_var.pop();
        self.propagate_outer_break_checks();
    }

    pub(crate) fn emit_while_let_stmt(
        &mut self,
        label: Option<&str>,
        pat: &Pattern,
        scrut: &Expr,
        body: &Block,
    ) {
        let flag = label.map(|l| {
            let f = self.fresh_tmp(&format!("brk_{}", l));
            self.writeln(&format!("local {}: boolean = false", f));
            f
        });
        self.loop_result_var.push(None);
        self.loop_labels.push((label.map(|s| s.to_string()), flag));

        self.writeln("while true do");
        self.indent += 1;
        let sv = self.emit_expr(scrut);
        let tmp = self.fresh_tmp("wl");
        self.writeln(&format!("local {} = {}", tmp, sv));
        let cond = self.pattern_condition(pat, &tmp);
        self.writeln(&format!("if not ({}) then break end", cond));
        self.emit_pattern_bindings(pat, &tmp, true);
        self.emit_block_body(body, None);
        self.indent -= 1;
        self.writeln("end");

        self.loop_labels.pop();
        self.loop_result_var.pop();
        self.propagate_outer_break_checks();
    }

    pub(crate) fn emit_for_stmt(
        &mut self,
        for_span: crate::span::Span,
        label: Option<&str>,
        pat: &Pattern,
        iter: &Expr,
        body: &Block,
    ) {
        let flag = label.map(|l| {
            let f = self.fresh_tmp(&format!("brk_{}", l));
            self.writeln(&format!("local {}: boolean = false", f));
            f
        });
        self.loop_result_var.push(None);
        self.loop_labels.push((label.map(|s| s.to_string()), flag));

        if let ExprKind::Range {
            start: Some(s),
            end: Some(e),
            inclusive,
        } = &iter.kind
        {
            // Emit hoisted `local _bv_buf = bv.buf` BEFORE the loop (O2)!
            let hoists = self.opt.loop_hoists.get(&for_span).cloned().unwrap_or_default();
            if !hoists.is_empty() && self.opts.annotate && !self.opts.minify {
                self.writeln("-- [rsluau] hoisted BufferVec pointer & stride offset");
            }
            for h in &hoists {
                self.writeln(&format!("local {}: buffer = {}.buf", h.buf_local, escape_ident(&h.bv_name)));
            }

            let sv = self.emit_expr(s);
            let ev = self.emit_expr(e);
            let var = match &pat.kind {
                PatternKind::Ident { name, .. } => escape_ident(name),
                PatternKind::Wildcard => "_".to_string(),
                _ => self.fresh_tmp("i"),
            };
            if *inclusive {
                self.writeln(&format!("for {} = {}, {} do", var, sv, ev));
            } else {
                self.writeln(&format!("for {} = {}, {} do", var, sv, format_minus_one(e, &ev)));
            }
            self.indent += 1;

            // Emit single `local _i_off = i * STRIDE` at start of loop body!
            let mut emitted_offs = Vec::new();
            for h in &hoists {
                if !emitted_offs.contains(&h.off_local) {
                    self.writeln(&format!("local {}: number = {} * {}", h.off_local, var, h.stride));
                    emitted_offs.push(h.off_local.clone());
                }
            }
            let prev_hoist_len = self.active_hoists.len();
            self.active_hoists.extend(hoists);

            self.emit_block_body(body, None);

            self.active_hoists.truncate(prev_hoist_len);
            self.indent -= 1;
            self.writeln("end");
        } else {
            let it_ty = self.expr_type(iter).unwrap_or(Type::Unknown);
            let src = self.emit_expr(iter);
            match it_ty.deref_all() {
                Type::HashMap(_, _) => {
                    let k = self.fresh_tmp("k");
                    let v = self.fresh_tmp("v");
                    self.writeln(&format!("for {}, {} in {} do", k, v, src));
                    self.indent += 1;
                    if let PatternKind::Tuple(elems) = &pat.kind {
                        if let Some(kp) = elems.first() {
                            self.emit_pattern_bindings(kp, &k, true);
                        }
                        if let Some(vp) = elems.get(1) {
                            self.emit_pattern_bindings(vp, &v, true);
                        }
                    } else {
                        let pair = self.fresh_tmp("kv");
                        self.writeln(&format!("local {} = {{ _0 = {}, _1 = {} }}", pair, k, v));
                        self.emit_pattern_bindings(pat, &pair, true);
                    }
                    self.emit_block_body(body, None);
                    self.indent -= 1;
                    self.writeln("end");
                }
                Type::BufferVec(elem) => {
                    self.prelude.bufvec_type = true;
                    let bv_var = if matches!(iter.kind, ExprKind::Ident(_)) {
                        src
                    } else {
                        let tmp = self.fresh_tmp("bv");
                        self.writeln(&format!("local {} = {}", tmp, src));
                        tmp
                    };
                    let idx = self.fresh_tmp("i");
                    self.writeln(&format!("for {} = 0, {}.len - 1 do", idx, bv_var));
                    self.indent += 1;
                    let item = self.fresh_tmp("elem");
                    if let Some(prim) = PackedPrim::from_type(elem) {
                        let (sz, _) = prim.size_align();
                        self.writeln(&format!(
                            "local {} = {}({}.buf, {} * {})",
                            item,
                            prim.luau_read_fn(),
                            bv_var,
                            idx,
                            sz
                        ));
                    } else {
                        self.prelude.bufvec_get_struct = true;
                        self.writeln(&format!(
                            "local {} = _rs_bufvec_get_struct({}, {})",
                            item, bv_var, idx
                        ));
                    }
                    self.emit_pattern_bindings(pat, &item, true);
                    self.emit_block_body(body, None);
                    self.indent -= 1;
                    self.writeln("end");
                }
                _ => {
                    let arr_var = if matches!(iter.kind, ExprKind::Ident(_)) {
                        src
                    } else {
                        let tmp = self.fresh_tmp("arr");
                        self.writeln(&format!("local {} = {}", tmp, src));
                        tmp
                    };
                    let idx = self.fresh_tmp("i");
                    self.writeln(&format!("for {} = 1, #{} do", idx, arr_var));
                    self.indent += 1;
                    match &pat.kind {
                        PatternKind::Ident { name, .. } => {
                            self.writeln(&format!(
                                "local {} = {}[{}]",
                                escape_ident(name),
                                arr_var,
                                idx
                            ));
                        }
                        PatternKind::Wildcard => {}
                        _ => {
                            let item = self.fresh_tmp("item");
                            self.writeln(&format!("local {} = {}[{}]", item, arr_var, idx));
                            self.emit_pattern_bindings(pat, &item, true);
                        }
                    }
                    self.emit_block_body(body, None);
                    self.indent -= 1;
                    self.writeln("end");
                }
            }
        }

        self.loop_labels.pop();
        self.loop_result_var.pop();
        self.propagate_outer_break_checks();
    }

    pub(crate) fn propagate_outer_break_checks(&mut self) {
        for (_, flag) in self.loop_labels.iter().rev() {
            if let Some(fl) = flag {
                let f = fl.clone();
                self.writeln(&format!("if {} then break end", f));
                break;
            }
        }
    }

    pub(crate) fn emit_block_body(&mut self, block: &Block, target: Option<&str>) {
        self.drop_scopes.push(Vec::new());
        for stmt in &block.stmts {
            self.emit_stmt(stmt);
        }
        if let Some(tail) = &block.tail {
            if let Some(t) = target {
                self.emit_expr_into_target(tail, t);
            } else {
                self.emit_expr_as_stmt(tail);
            }
        }
        self.emit_drops_for_top_scope();
        self.drop_scopes.pop();
    }
}

fn is_direct_index(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::Index { expr, index }
        if matches!(expr.kind, ExprKind::Ident(_)) && matches!(index.kind, ExprKind::Ident(_) | ExprKind::Int(..)))
}

fn assign_rhs_prec(op: AssignOp) -> u8 {
    match op {
        AssignOp::Assign => 0,
        AssignOp::AddAssign | AssignOp::SubAssign => 6,
        AssignOp::MulAssign | AssignOp::DivAssign | AssignOp::RemAssign => 7,
        _ => 0,
    }
}

fn combine_assign_op(op: AssignOp, cur: &str, rhs: &str, ty: &Type) -> String {
    match op {
        AssignOp::AddAssign => format!("{} + {}", cur, rhs),
        AssignOp::SubAssign => format!("{} - {}", cur, rhs),
        AssignOp::MulAssign => format!("{} * {}", cur, rhs),
        AssignOp::DivAssign if ty.is_int() => format!("(math.modf({} / {}) + 0)", cur, rhs),
        AssignOp::DivAssign => format!("{} / {}", cur, rhs),
        AssignOp::RemAssign if ty.is_int() => format!("(math.fmod({}, {}) + 0)", cur, rhs),
        AssignOp::RemAssign => format!("math.fmod({}, {})", cur, rhs),
        AssignOp::BitAndAssign => format!("bit32.band({}, {})", cur, rhs),
        AssignOp::BitOrAssign => format!("bit32.bor({}, {})", cur, rhs),
        AssignOp::BitXorAssign => format!("bit32.bxor({}, {})", cur, rhs),
        AssignOp::ShlAssign => format!("bit32.lshift({}, {})", cur, rhs),
        AssignOp::ShrAssign if ty.is_int() && !ty.is_unsigned_int() => format!("bit32.arshift({}, {})", cur, rhs),
        AssignOp::ShrAssign => format!("bit32.rshift({}, {})", cur, rhs),
        AssignOp::Assign => rhs.to_string(),
    }
}

fn is_valid_luau_call_stmt(code: &str) -> bool {
    if code.starts_with("if ") || code.starts_with('(') || code.starts_with("not ") {
        return false;
    }
    code.starts_with("buffer.") || code.ends_with(')')
}
