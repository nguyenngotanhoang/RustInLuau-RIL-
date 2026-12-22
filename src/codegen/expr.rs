use crate::ast::*;
use crate::span::Span;
use crate::typecheck::type_owner_name;
use crate::types::{PackedPrim, Type, VariantShape};

use super::{
    escape_field, escape_ident, format_byte_offset, format_hoisted_offset, is_atomic_expr,
    is_simple_inline_expr, quote_luau_string, LuauCodegen,
};

/// Luau operator precedence table (lowest to highest) so we ONLY emit parentheses
/// when actually required by Luau's grammar!
pub(crate) fn luau_bin_prec(op: BinOp) -> u8 {
    match op {
        BinOp::Or => 1,
        BinOp::And => 2,
        BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => 3,
        BinOp::Add | BinOp::Sub => 5,
        BinOp::Mul | BinOp::Div | BinOp::Rem => 6,
        // Bitwise compiles to `bit32.band(...)` function calls -> atomic precedence (10)
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => 10,
    }
}

impl<'a> LuauCodegen<'a> {
    pub(crate) fn emit_expr(&mut self, expr: &Expr) -> String {
        self.emit_expr_prec(expr, 0)
    }

    /// Emits a negated boolean condition cleanly:
    /// `not (a == b)` -> `a ~= b`, `not (a < b)` -> `a >= b`, etc.
    pub(crate) fn emit_negated_cond(&mut self, expr: &Expr) -> String {
        match &expr.kind {
            ExprKind::Unary {
                op: UnaryOp::Not,
                expr: inner,
            } => self.emit_expr(inner),
            ExprKind::Binary { op, left, right } => {
                let flipped = match op {
                    BinOp::Eq => Some(BinOp::NotEq),
                    BinOp::NotEq => Some(BinOp::Eq),
                    BinOp::Lt => Some(BinOp::GtEq),
                    BinOp::LtEq => Some(BinOp::Gt),
                    BinOp::Gt => Some(BinOp::LtEq),
                    BinOp::GtEq => Some(BinOp::Lt),
                    _ => None,
                };
                if let Some(new_op) = flipped {
                    let fake = Expr {
                        kind: ExprKind::Binary {
                            op: new_op,
                            left: left.clone(),
                            right: right.clone(),
                        },
                        span: expr.span,
                    };
                    return self.emit_expr(&fake);
                }
                let s = self.emit_expr_prec(expr, 7);
                format!("not {}", s)
            }
            _ => {
                let s = self.emit_expr_prec(expr, 7);
                format!("not {}", s)
            }
        }
    }

    pub(crate) fn emit_expr_prec(&mut self, expr: &Expr, parent_prec: u8) -> String {
        if let Some(plan) = self.opt.fused_iters.get(&expr.span).cloned() {
            let ty = self
                .types
                .expr_types
                .get(&expr.span)
                .cloned()
                .unwrap_or(Type::Unknown);
            let tmp = self.fresh_tmp("iter");
            self.emit_fused_iter(&plan, Some(&tmp), &ty);
            return tmp;
        }

        match &expr.kind {
            ExprKind::Int(v, _) => format!("{}", v),
            ExprKind::Float(v, _) => {
                if v.fract() == 0.0 && v.is_finite() {
                    format!("{:.1}", v)
                } else {
                    format!("{}", v)
                }
            }
            ExprKind::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            ExprKind::Str(s) => quote_luau_string(s),
            ExprKind::Char(c) => quote_luau_string(&c.to_string()),
            ExprKind::Unit => "nil".to_string(),

            ExprKind::Ident(name) => {
                if let Some(renamed) = self.var_renames.get(name) {
                    return renamed.clone();
                }
                if name == "None" {
                    self.prelude.option_none = true;
                    return "_NONE".to_string();
                }
                if let Some((_, global)) = self.types.extern_statics.get(name) {
                    return global.clone();
                }
                if let Some(sig) = self.types.functions.get(name) {
                    if let Some(g) = &sig.luau_global {
                        return g.clone();
                    }
                }
                if let Some(sinfo) = self.types.structs.get(name) {
                    if sinfo.is_unit {
                        return "{}".to_string();
                    }
                }
                escape_ident(name)
            }

            ExprKind::Path(segs, _) => {
                if segs.len() == 2 {
                    let (lhs, rhs) = (&segs[0], &segs[1]);
                    if lhs == "Option" && rhs == "None" {
                        self.prelude.option_none = true;
                        return "_NONE".to_string();
                    }
                    if let Some(einfo) = self.types.enums.get(lhs) {
                        if let Some(v) = einfo.variants.iter().find(|v| &v.name == rhs) {
                            if v.kind_tag == VariantShape::Unit {
                                return format!("{{ _tag = \"{}\" :: \"{}\" }}", rhs, rhs);
                            }
                        }
                    }
                    let owner = if lhs == "Self" {
                        self.current_owner.clone().unwrap_or_else(|| lhs.clone())
                    } else {
                        lhs.clone()
                    };
                    return format!("{}__{}", owner, rhs);
                }
                escape_ident(segs.last().map(|s| s.as_str()).unwrap_or(""))
            }

            ExprKind::Unary { op, expr: inner } => {
                let my_prec = 7u8;
                let v = self.emit_expr_prec(inner, my_prec);
                let out = match op {
                    UnaryOp::Neg if v.starts_with('-') => format!("-({})", v),
                    UnaryOp::Neg => format!("-{}", v),
                    UnaryOp::Not => {
                        let is_int = self
                            .expr_type(inner)
                            .map_or(false, |t| t.deref_all().is_int());
                        if is_int {
                            return format!("bit32.bnot({})", self.emit_expr(inner));
                        } else {
                            format!("not {}", v)
                        }
                    }
                };
                if parent_prec > my_prec {
                    format!("({})", out)
                } else {
                    out
                }
            }

            ExprKind::Binary { op, left, right } => {
                let my_prec = luau_bin_prec(*op);
                let lty = self.expr_type(left).map(|t| t.deref_all().clone());

                // Bitwise operations -> direct atomic `bit32.*` calls (no wrapping parens!)
                match op {
                    BinOp::BitAnd => {
                        return format!("bit32.band({}, {})", self.emit_expr(left), self.emit_expr(right));
                    }
                    BinOp::BitOr => {
                        return format!("bit32.bor({}, {})", self.emit_expr(left), self.emit_expr(right));
                    }
                    BinOp::BitXor => {
                        return format!("bit32.bxor({}, {})", self.emit_expr(left), self.emit_expr(right));
                    }
                    BinOp::Shl => {
                        return format!("bit32.lshift({}, {})", self.emit_expr(left), self.emit_expr(right));
                    }
                    BinOp::Shr => {
                        let fn_name = if lty.as_ref().map_or(false, |t| !t.is_unsigned_int() && t.is_int()) {
                            "bit32.arshift"
                        } else {
                            "bit32.rshift"
                        };
                        return format!("{}({}, {})", fn_name, self.emit_expr(left), self.emit_expr(right));
                    }
                    _ => {}
                }

                // Structural equality for structs/enums/collections
                if matches!(op, BinOp::Eq | BinOp::NotEq) {
                    if let Some(t) = &lty {
                        let neg = if *op == BinOp::NotEq { "not " } else { "" };
                        match t {
                            Type::Struct(sname, _) | Type::Enum(sname, _) => {
                                let l = self.emit_expr(left);
                                let r = self.emit_expr(right);
                                let eq_key = format!("{}__eq", sname);
                                if self.types.methods.contains_key(&(sname.clone(), "eq".to_string()))
                                    && self.is_fn_reachable(&eq_key)
                                {
                                    let s = format!("{}{}__eq({}, {})", neg, sname, l, r);
                                    return if parent_prec > 7 && !neg.is_empty() {
                                        format!("({})", s)
                                    } else {
                                        s
                                    };
                                }
                                self.prelude.eq = true;
                                return format!("{}_rs_eq({}, {})", neg, l, r);
                            }
                            Type::Option(_)
                            | Type::Result(_, _)
                            | Type::Vec(_)
                            | Type::Array(_, _)
                            | Type::Tuple(_) => {
                                let l = self.emit_expr(left);
                                let r = self.emit_expr(right);
                                self.prelude.eq = true;
                                return format!("{}_rs_eq({}, {})", neg, l, r);
                            }
                            _ => {}
                        }
                    }
                }

                // Integer division truncation toward zero (for signed ints) vs floor div (unsigned)
                if *op == BinOp::Div {
                    if let Some(t) = &lty {
                        if t.is_unsigned_int() {
                            let l = self.emit_expr_prec(left, my_prec);
                            let r = self.emit_expr_prec(right, my_prec + 1);
                            let out = format!("{} // {}", l, r);
                            return if parent_prec > my_prec { format!("({})", out) } else { out };
                        } else if t.is_int() {
                            let l = self.emit_expr_prec(left, 6);
                            let r = self.emit_expr_prec(right, 7);
                            return format!("(math.modf({} / {}) + 0)", l, r);
                        }
                    }
                }

                // String concatenation `+` -> `..` (prec 4 in Luau)
                if *op == BinOp::Add && matches!(lty, Some(Type::Str)) {
                    let l = self.emit_expr_prec(left, 4);
                    let r = self.emit_expr_prec(right, 4);
                    let out = format!("{} .. {}", l, r);
                    return if parent_prec > 4 { format!("({})", out) } else { out };
                }

                let l = match (&left.kind, op, &right.kind) {
                    (
                        ExprKind::Binary { op: BinOp::Rem, left: x, right: divisor },
                        BinOp::Eq | BinOp::NotEq,
                        ExprKind::Int(0, _),
                    ) if matches!(divisor.kind, ExprKind::Int(n, _) if n > 0 && (n as u64).is_power_of_two())
                        && lty.as_ref().is_some_and(Type::is_int) =>
                    {
                        format!("{} % {}", self.emit_expr_prec(x, 6), self.emit_expr(divisor))
                    }
                    _ => self.emit_expr_prec(left, my_prec),
                };
                let r = self.emit_expr_prec(right, my_prec + 1);
                if *op == BinOp::Rem && !lty.as_ref().is_some_and(Type::is_unsigned_int) {
                    return if lty.as_ref().is_some_and(Type::is_int) {
                        format!("(math.fmod({}, {}) + 0)", l, r)
                    } else {
                        format!("math.fmod({}, {})", l, r)
                    };
                }

                let op_str = match op {
                    BinOp::Add => "+",
                    BinOp::Sub => "-",
                    BinOp::Mul => "*",
                    BinOp::Div => "/",
                    BinOp::Rem => "%",
                    BinOp::And => "and",
                    BinOp::Or => "or",
                    BinOp::Eq => "==",
                    BinOp::NotEq => "~=",
                    BinOp::Lt => "<",
                    BinOp::LtEq => "<=",
                    BinOp::Gt => ">",
                    BinOp::GtEq => ">=",
                    _ => unreachable!(),
                };
                let out = format!("{} {} {}", l, op_str, r);
                if parent_prec > my_prec {
                    format!("({})", out)
                } else {
                    out
                }
            }

            ExprKind::Assign { op, target, value } => {
                self.emit_assign(*op, target, value);
                "nil".to_string()
            }

            ExprKind::Cast { expr: inner, ty } => {
                let target = self.resolve_type_expr_simple(ty, &self.current_subst);
                let src_is_float = self
                    .expr_type(inner)
                    .map_or(false, |t| t.deref_all().is_float());
                match target {
                    Type::U8 => format!("bit32.band(math.floor({}), 0xFF)", self.emit_expr(inner)),
                    Type::U16 => format!("bit32.band(math.floor({}), 0xFFFF)", self.emit_expr(inner)),
                    Type::U32 | Type::USize => format!("bit32.bor({}, 0)", self.emit_expr(inner)),
                    Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::ISize if src_is_float => {
                        let v = self.emit_expr(inner);
                        let out = format!("if {} >= 0 then math.floor({}) else math.ceil({})", v, v, v);
                        if parent_prec > 0 { format!("({})", out) } else { out }
                    }
                    _ => self.emit_expr_prec(inner, parent_prec),
                }
            }

            ExprKind::Ref { expr: inner, .. } | ExprKind::Deref(inner) => {
                self.emit_expr_prec(inner, parent_prec)
            }

            ExprKind::Try(inner) => self.emit_try_expr(inner, expr.span),

            ExprKind::Await(inner) => {
                let ity = self.expr_type(inner).unwrap_or(Type::Unknown);
                let val = self.emit_expr(inner);
                match ity.deref_all() {
                    Type::TaskHandle(_) => {
                        self.prelude.async_await = true;
                        format!("_rs_await({})", val)
                    }
                    // Direct async fn call uses Luau's zero-overhead stackful coroutines!
                    _ => val,
                }
            }

            ExprKind::Call { callee, args } => self.emit_call(callee, args, expr.span),

            ExprKind::MethodCall {
                receiver,
                method,
                args,
                ..
            } => self.emit_method_call(receiver, method, args, expr.span),

            ExprKind::Field { expr: obj, field } => {
                // Turbo: BufferVec<PackedStruct> direct field read (`particles[i].x`) with hoisting!
                if let ExprKind::Index { expr: bv_expr, index } = &obj.kind {
                    if let Some((layout, pf)) = self.lookup_bufvec_packed_field(bv_expr, field) {
                        let (buf_expr, off_expr) =
                            if let Some(hoist) = self.find_active_hoist(bv_expr, index).cloned() {
                                (hoist.buf_local, format_hoisted_offset(&hoist.off_local, pf.offset))
                            } else {
                                let bv_s = self.emit_expr(bv_expr);
                                let idx_s = self.emit_expr(index);
                                (
                                    format!("{}.buf", bv_s),
                                    format_byte_offset(index, &idx_s, layout.stride, pf.offset),
                                )
                            };
                        let read = format!("{}({}, {})", pf.prim.luau_read_fn(), buf_expr, off_expr);
                        return if pf.prim == PackedPrim::Bool {
                            let out = format!("{} ~= 0", read);
                            if parent_prec > 3 { format!("({})", out) } else { out }
                        } else {
                            read
                        };
                    }
                }
                // Standalone #[packed] struct field read (`p.x`)
                if let Some((_, pf)) = self.lookup_packed_field(obj, field) {
                    let obj_s = self.emit_expr(obj);
                    let read = format!("{}({}, {})", pf.prim.luau_read_fn(), obj_s, pf.offset);
                    return if pf.prim == PackedPrim::Bool {
                        let out = format!("{} ~= 0", read);
                        if parent_prec > 3 { format!("({})", out) } else { out }
                    } else {
                        read
                    };
                }
                let o = self.emit_expr_prec(obj, 9);
                format!("{}.{}", o, escape_field(field))
            }

            ExprKind::TupleIndex { expr: obj, index } => {
                let o = self.emit_expr_prec(obj, 9);
                format!("{}._{}", o, index)
            }

            ExprKind::Index { expr: obj, index } => {
                let o = self.emit_expr_prec(obj, 9);
                let idx = self.emit_expr(index);
                match self.expr_type(obj).map(|t| t.deref_all().clone()) {
                    Some(Type::BufferVec(elem)) => {
                        self.prelude.bufvec_type = true;
                        if let Some(prim) = PackedPrim::from_type(&elem) {
                            let (sz, _) = prim.size_align();
                            let off = format_byte_offset(index, &idx, sz, 0);
                            let r = format!("{}({}.buf, {})", prim.luau_read_fn(), o, off);
                            if prim == PackedPrim::Bool {
                                let out = format!("{} ~= 0", r);
                                if parent_prec > 3 { format!("({})", out) } else { out }
                            } else {
                                r
                            }
                        } else {
                            self.prelude.bufvec_get_struct = true;
                            format!("_rs_bufvec_get_struct({}, {})", o, idx)
                        }
                    }
                    Some(Type::HashMap(_, _)) => format!("{}[{}]", o, idx),
                    Some(Type::Str) => {
                        let idx_p1 = format_plus_one(index, &idx);
                        format!("string.sub({}, {}, {})", o, idx_p1, idx_p1)
                    }
                    _ => format!("{}[{}]", o, format_plus_one(index, &idx)),
                }
            }

            ExprKind::Tuple(elems) => {
                let fs: Vec<String> = elems
                    .iter()
                    .enumerate()
                    .map(|(i, e)| format!("_{} = {}", i, self.emit_expr(e)))
                    .collect();
                format!("{{ {} }}", fs.join(", "))
            }

            ExprKind::Array(elems) => {
                let es: Vec<String> = elems.iter().map(|e| self.emit_expr(e)).collect();
                format!("{{ {} }}", es.join(", "))
            }

            ExprKind::ArrayRepeat { value, count } => {
                let v = self.emit_expr(value);
                let c = self.emit_expr(count);
                format!("table.create({}, {})", c, v)
            }

            ExprKind::StructLit { path, fields, rest } => {
                if path.len() >= 2 {
                    let ename = &path[path.len() - 2];
                    let vname = &path[path.len() - 1];
                    if self.types.enums.contains_key(ename) {
                        let mut parts = vec![format!("_tag = \"{}\" :: \"{}\"", vname, vname)];
                        for (fnm, fex) in fields {
                            parts.push(format!("{} = {}", escape_field(fnm), self.emit_expr(fex)));
                        }
                        return format!("{{ {} }}", parts.join(", "));
                    }
                }

                let raw_name = path.last().cloned().unwrap_or_default();
                let sname = if raw_name == "Self" {
                    self.current_owner.clone().unwrap_or(raw_name)
                } else {
                    raw_name
                };

                if let Some(layout) = self.types.packed_layouts.get(&sname).cloned() {
                    let tmp = self.fresh_tmp(&sname.to_lowercase());
                    self.writeln(&format!("local {}: buffer = buffer.create({})", tmp, layout.stride));
                    if let Some(r) = rest {
                        let rv = self.emit_expr(r);
                        self.writeln(&format!("buffer.copy({}, 0, {}, 0, {})", tmp, rv, layout.stride));
                    }
                    for (fnm, fex) in fields {
                        if let Some(pf) = layout.field(fnm) {
                            let fv = self.emit_expr(fex);
                            let wv = if pf.prim == PackedPrim::Bool {
                                format!("if {} then 1 else 0", fv)
                            } else {
                                fv
                            };
                            self.writeln(&format!(
                                "{}({}, {}, {})",
                                pf.prim.luau_write_fn(),
                                tmp,
                                pf.offset,
                                wv
                            ));
                        }
                    }
                    return tmp;
                }

                if let Some(r) = rest {
                    let rv = self.emit_expr(r);
                    let tmp = self.fresh_tmp("st");
                    self.writeln(&format!("local {} = table.clone({})", tmp, rv));
                    for (fnm, fex) in fields {
                        let fv = self.emit_expr(fex);
                        self.writeln(&format!("{}.{} = {}", tmp, escape_field(fnm), fv));
                    }
                    return tmp;
                }
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(fnm, fex)| format!("{} = {}", escape_field(fnm), self.emit_expr(fex)))
                    .collect();
                format!("{{ {} }}", parts.join(", "))
            }

            ExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let s = start
                    .as_ref()
                    .map(|e| self.emit_expr(e))
                    .unwrap_or_else(|| "0".into());
                let e = end
                    .as_ref()
                    .map(|e| self.emit_expr(e))
                    .unwrap_or_else(|| "0".into());
                format!("{{ start = {}, stop = {}, inclusive = {} }}", s, e, inclusive)
            }

            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                if then_branch.stmts.is_empty() {
                    if let (Some(t_tail), Some(eb)) = (&then_branch.tail, else_branch) {
                        if let ExprKind::Block(eb_block) = &eb.kind {
                            if eb_block.stmts.is_empty() {
                                if let Some(e_tail) = &eb_block.tail {
                                    if is_simple_inline_expr(t_tail) && is_simple_inline_expr(e_tail) {
                                        let c = self.emit_expr(cond);
                                        let tv = self.emit_expr(t_tail);
                                        let ev = self.emit_expr(e_tail);
                                        let out = format!("if {} then {} else {}", c, tv, ev);
                                        return if parent_prec > 0 { format!("({})", out) } else { out };
                                    }
                                }
                            }
                        }
                    }
                }
                let tmp = self.fresh_tmp("if");
                let t_ann = self.expr_type(expr).map(|t| self.luau_type(&t));
                self.emit_temp_decl(&tmp, t_ann.as_deref());
                self.emit_if_stmt(cond, then_branch, else_branch.as_deref(), Some(&tmp));
                tmp
            }

            ExprKind::IfLet {
                pat,
                expr: scrut,
                then_branch,
                else_branch,
            } => {
                let tmp = self.fresh_tmp("iflet");
                let t_ann = self.expr_type(expr).map(|t| self.luau_type(&t));
                self.emit_temp_decl(&tmp, t_ann.as_deref());
                self.emit_if_let_stmt(pat, scrut, then_branch, else_branch.as_deref(), Some(&tmp));
                tmp
            }

            ExprKind::Match { scrutinee, arms } => {
                let tmp = self.fresh_tmp("match");
                let t_ann = self.expr_type(expr).map(|t| self.luau_type(&t));
                self.emit_temp_decl(&tmp, t_ann.as_deref());
                self.emit_match_stmt(scrutinee, arms, Some(&tmp));
                tmp
            }

            ExprKind::Block(_) => {
                let tmp = self.fresh_tmp("blk");
                let t_ann = self.expr_type(expr).map(|t| self.luau_type(&t));
                self.emit_temp_decl(&tmp, t_ann.as_deref());
                self.emit_expr_into_target(expr, &tmp);
                tmp
            }

            ExprKind::Loop { label, body } => {
                let tmp = self.fresh_tmp("loop");
                let t_ann = self.expr_type(expr).map(|t| self.luau_type(&t));
                self.emit_temp_decl(&tmp, t_ann.as_deref());
                self.emit_loop_stmt(label.as_deref(), body, Some(&tmp));
                tmp
            }

            ExprKind::While { .. }
            | ExprKind::WhileLet { .. }
            | ExprKind::For { .. }
            | ExprKind::Break { .. }
            | ExprKind::Continue { .. }
            | ExprKind::Return(_) => {
                self.emit_expr_as_stmt(expr);
                "nil".to_string()
            }

            ExprKind::Closure { params, body, .. } => {
                let inferred_params = match self.expr_type(expr) {
                    Some(Type::Fn { params: ps, .. }) => ps,
                    _ => Vec::new(),
                };
                let ps: Vec<String> = params
                    .iter()
                    .enumerate()
                    .map(|(i, (n, _))| {
                        let name = escape_ident(n);
                        if let Some(pty) = inferred_params.get(i) {
                            let ltype = self.luau_type(pty);
                            if ltype != "any" && ltype != "()" {
                                return format!("{}: {}", name, ltype);
                            }
                        }
                        name
                    })
                    .collect();
                if is_simple_inline_expr(body) {
                    let b = self.emit_expr(body);
                    format!("function({}) return {} end", ps.join(", "), b)
                } else {
                    let tmp = self.fresh_tmp("fn");
                    self.writeln(&format!("local function {}({})", tmp, ps.join(", ")));
                    self.indent += 1;
                    let b = self.emit_expr(body);
                    self.writeln(&format!("return {}", b));
                    self.indent -= 1;
                    self.writeln("end");
                    tmp
                }
            }

            ExprKind::MacroCall {
                name,
                args,
                match_pat,
            } => self.emit_macro_expr(name, args, match_pat.as_ref()),
        }
    }

    // ==================== CALLS & METHODS ====================

    fn emit_call(&mut self, callee: &Expr, args: &[Expr], call_span: Span) -> String {
        if let Some(mangled) = self.opt.generic_call_targets.get(&call_span).cloned() {
            let arg_s: Vec<String> = args.iter().map(|a| self.emit_expr(a)).collect();
            return format!("{}({})", mangled, arg_s.join(", "));
        }

        if let ExprKind::Ident(name) = &callee.kind {
            if name == "Some" {
                self.prelude.option_some = true;
                let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                return format!("_Some({})", v);
            }
            if name == "Ok" {
                self.prelude.result_ok = true;
                let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                return format!("_Ok({})", v);
            }
            if name == "Err" {
                self.prelude.result_err = true;
                let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                return format!("_Err({})", v);
            }
            if name == "pcall_result" {
                self.prelude.pcall = true;
                let f = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                return format!("_rs_pcall({})", f);
            }
            if let Some(sinfo) = self.types.structs.get(name) {
                if sinfo.is_tuple {
                    let fields: Vec<String> = args
                        .iter()
                        .enumerate()
                        .map(|(i, a)| format!("_{} = {}", i, self.emit_expr(a)))
                        .collect();
                    return format!("{{ {} }}", fields.join(", "));
                }
            }
        }

        if let ExprKind::Path(segs, _) = &callee.kind {
            if segs.len() == 2 {
                let (lhs, rhs) = (&segs[0], &segs[1]);
                if lhs == "Vec" {
                    if rhs == "new" {
                        return "{}".to_string();
                    }
                    if rhs == "with_capacity" {
                        let cap = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "16".into());
                        return format!("table.create({})", cap);
                    }
                }
                if lhs == "BufferVec" && (rhs == "new" || rhs == "with_capacity") {
                    self.prelude.bufvec_new = true;
                    let cap = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "16".into());
                    let stride = match self.types.expr_types.get(&call_span) {
                        Some(Type::BufferVec(elem)) => self.element_stride(elem),
                        _ => 4,
                    };
                    return format!("_rs_bufvec_new({}, {})", stride, cap);
                }
                if lhs == "HashMap" && rhs == "new" {
                    return "{}".to_string();
                }
                if lhs == "String" && rhs == "new" {
                    return "\"\"".to_string();
                }
                if lhs == "String" && rhs == "from" {
                    return args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "\"\"".into());
                }
                if lhs == "Option" && rhs == "Some" {
                    self.prelude.option_some = true;
                    let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                    return format!("_Some({})", v);
                }
                if lhs == "Result" && rhs == "Ok" {
                    self.prelude.result_ok = true;
                    let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                    return format!("_Ok({})", v);
                }
                if lhs == "Result" && rhs == "Err" {
                    self.prelude.result_err = true;
                    let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                    return format!("_Err({})", v);
                }
                if self.types.enums.contains_key(lhs) {
                    let mut parts = vec![format!("_tag = \"{}\" :: \"{}\"", rhs, rhs)];
                    for (i, a) in args.iter().enumerate() {
                        parts.push(format!("_{} = {}", i, self.emit_expr(a)));
                    }
                    return format!("{{ {} }}", parts.join(", "));
                }
            }
        }

        let c = self.emit_expr(callee);
        let arg_s: Vec<String> = args.iter().map(|a| self.emit_expr(a)).collect();
        format!("{}({})", c, arg_s.join(", "))
    }

    fn emit_method_call(
        &mut self,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        call_span: Span,
    ) -> String {
        let rty = self.expr_type(receiver).unwrap_or(Type::Unknown);
        let base = rty.deref_all().clone();
        let recv_s = self.emit_expr(receiver);

        let owner = type_owner_name(&base);
        if self.types.methods.contains_key(&(owner.clone(), method.to_string())) {
            let mut all_args = vec![recv_s];
            for a in args {
                all_args.push(self.emit_expr(a));
            }
            return format!("{}__{}({})", owner, method, all_args.join(", "));
        }

        if let Some(res) = self.types.method_resolutions.get(&call_span) {
            if res.is_extern_method {
                let arg_s: Vec<String> = args.iter().map(|a| self.emit_expr(a)).collect();
                let call = format!("{}:{}({})", recv_s, method, arg_s.join(", "));
                if matches!(self.expr_type_span(call_span), Some(Type::Option(_))) {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let tmp = self.fresh_tmp("opt");
                    self.writeln(&format!("local {} = {}", tmp, call));
                    return format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp);
                }
                return call;
            }
        }

        if method == "clone" {
            if base.is_copy(&self.types.copy_types)
                && !self.types.packed_layouts.contains_key(&owner)
            {
                return recv_s;
            }
            self.prelude.clone = true;
            return format!("_rs_clone({})", recv_s);
        }
        if method == "to_string" {
            return format!("tostring({})", recv_s);
        }

        match &base {
            Type::Vec(_) => match method {
                "push" => {
                    let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("table.insert({}, {})", recv_s, v)
                }
                "pop" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let tmp = self.fresh_tmp("pop");
                    self.writeln(&format!("local {} = table.remove({})", tmp, recv_s));
                    format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp)
                }
                "len" => format!("#{}", recv_s),
                "is_empty" => format!("#{} == 0", recv_s),
                "clear" => format!("table.clear({})", recv_s),
                "sort" => format!("table.sort({})", recv_s),
                "reverse" => {
                    self.prelude.vec_reverse = true;
                    format!("_rs_vec_reverse({})", recv_s)
                }
                "remove" => {
                    let idx_e = args.first();
                    let idx_s = idx_e.map(|a| self.emit_expr(a)).unwrap_or_else(|| "0".into());
                    let p1 = idx_e.map(|e| format_plus_one(e, &idx_s)).unwrap_or(idx_s);
                    format!("table.remove({}, {})", recv_s, p1)
                }
                "swap_remove" => {
                    self.prelude.vec_swap_remove = true;
                    let idx = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "0".into());
                    format!("_rs_vec_swap_remove({}, {})", recv_s, idx)
                }
                "get" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let idx_e = args.first();
                    let idx_s = idx_e.map(|a| self.emit_expr(a)).unwrap_or_else(|| "0".into());
                    let p1 = idx_e.map(|e| format_plus_one(e, &idx_s)).unwrap_or(idx_s);
                    let tmp = self.fresh_tmp("get");
                    self.writeln(&format!("local {} = {}[{}]", tmp, recv_s, p1));
                    format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp)
                }
                "first" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let tmp = self.fresh_tmp("first");
                    self.writeln(&format!("local {} = {}[1]", tmp, recv_s));
                    format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp)
                }
                "last" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let tmp = self.fresh_tmp("last");
                    self.writeln(&format!("local {} = {}[#{}]", tmp, recv_s, recv_s));
                    format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp)
                }
                "contains" => {
                    let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("table.find({}, {}) ~= nil", recv_s, v)
                }
                "iter" | "into_iter" => recv_s,
                _ => format!("{}:{}()", recv_s, method),
            },

            Type::BufferVec(elem) => {
                self.prelude.bufvec_type = true;
                match method {
                    "len" => format!("{}.len", recv_s),
                    "capacity" => format!("{}.cap", recv_s),
                    "is_empty" => format!("{}.len == 0", recv_s),
                    "clear" => format!("{}.len = 0", recv_s),
                    "push" => {
                        // Zero-allocation in-place emplace for `BufferVec<PackedStruct>::push(Struct { ... })`!
                        if let Some(arg0) = args.first() {
                            if let ExprKind::StructLit {
                                path,
                                fields,
                                rest: None,
                            } = &arg0.kind
                            {
                                let sname = path.last().cloned().unwrap_or_default();
                                if let Some(layout) = self.types.packed_layouts.get(&sname).cloned()
                                {
                                    self.prelude.bufvec_grow = true;
                                    self.writeln(&format!(
                                        "if {}.len >= {}.cap then _rs_bufvec_grow({}) end",
                                        recv_s, recv_s, recv_s
                                    ));
                                    let base = self.fresh_tmp("off");
                                    self.writeln(&format!(
                                        "local {}: number = {}.len * {}",
                                        base, recv_s, layout.stride
                                    ));
                                    for (fnm, fex) in fields {
                                        if let Some(pf) = layout.field(fnm) {
                                            let fv = self.emit_expr(fex);
                                            let wv = if pf.prim == PackedPrim::Bool {
                                                format!("if {} then 1 else 0", fv)
                                            } else {
                                                fv
                                            };
                                            let off_expr = format_hoisted_offset(&base, pf.offset);
                                            self.writeln(&format!(
                                                "{}({}.buf, {}, {})",
                                                pf.prim.luau_write_fn(),
                                                recv_s,
                                                off_expr,
                                                wv
                                            ));
                                        }
                                    }
                                    self.writeln(&format!("{}.len += 1", recv_s));
                                    return String::new();
                                }
                            }
                        }
                        let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        if let Some(prim) = PackedPrim::from_type(elem) {
                            self.prelude.bufvec_grow = true;
                            let (sz, _) = prim.size_align();
                            self.writeln(&format!(
                                "if {}.len >= {}.cap then _rs_bufvec_grow({}) end",
                                recv_s, recv_s, recv_s
                            ));
                            let wv = if prim == PackedPrim::Bool {
                                format!("if {} then 1 else 0", v)
                            } else {
                                v
                            };
                            self.writeln(&format!(
                                "{}({}.buf, {}.len * {}, {})",
                                prim.luau_write_fn(),
                                recv_s,
                                recv_s,
                                sz,
                                wv
                            ));
                            self.writeln(&format!("{}.len += 1", recv_s));
                            String::new()
                        } else {
                            self.prelude.bufvec_push_struct = true;
                            format!("_rs_bufvec_push_struct({}, {})", recv_s, v)
                        }
                    }
                    "get" => {
                        let idx_e = args.first();
                        let idx_s = idx_e.map(|a| self.emit_expr(a)).unwrap_or_else(|| "0".into());
                        if let Some(prim) = PackedPrim::from_type(elem) {
                            let (sz, _) = prim.size_align();
                            let off = idx_e
                                .map(|e| format_byte_offset(e, &idx_s, sz, 0))
                                .unwrap_or(idx_s);
                            let r = format!("{}({}.buf, {})", prim.luau_read_fn(), recv_s, off);
                            if prim == PackedPrim::Bool {
                                format!("{} ~= 0", r)
                            } else {
                                r
                            }
                        } else {
                            self.prelude.bufvec_get_struct = true;
                            format!("_rs_bufvec_get_struct({}, {})", recv_s, idx_s)
                        }
                    }
                    "set" => {
                        let idx_e = args.first();
                        let idx_s = idx_e.map(|a| self.emit_expr(a)).unwrap_or_else(|| "0".into());
                        let v = args.get(1).map(|a| self.emit_expr(a)).unwrap_or_default();
                        if let Some(prim) = PackedPrim::from_type(elem) {
                            let (sz, _) = prim.size_align();
                            let off = idx_e
                                .map(|e| format_byte_offset(e, &idx_s, sz, 0))
                                .unwrap_or(idx_s);
                            format!("{}({}.buf, {}, {})", prim.luau_write_fn(), recv_s, off, v)
                        } else {
                            let off = if idx_e.map_or(false, is_atomic_expr) {
                                format!("{} * {}.stride", idx_s, recv_s)
                            } else {
                                format!("({}) * {}.stride", idx_s, recv_s)
                            };
                            format!(
                                "buffer.copy({}.buf, {}, {}, 0, {}.stride)",
                                recv_s, off, v, recv_s
                            )
                        }
                    }
                    "pop" => {
                        self.prelude.option_some = true;
                        self.prelude.option_none = true;
                        let tmp = self.fresh_tmp("bpop");
                        self.writeln(&format!("local {}", tmp));
                        self.writeln(&format!("if {}.len == 0 then", recv_s));
                        self.indent += 1;
                        self.writeln(&format!("{} = _NONE", tmp));
                        self.indent -= 1;
                        self.writeln("else");
                        self.indent += 1;
                        self.writeln(&format!("{}.len -= 1", recv_s));
                        if let Some(prim) = PackedPrim::from_type(elem) {
                            let (sz, _) = prim.size_align();
                            self.writeln(&format!(
                                "{} = _Some({}({}.buf, {}.len * {}))",
                                tmp,
                                prim.luau_read_fn(),
                                recv_s,
                                recv_s,
                                sz
                            ));
                        } else {
                            self.prelude.bufvec_get_struct = true;
                            self.writeln(&format!(
                                "{} = _Some(_rs_bufvec_get_struct({}, {}.len))",
                                tmp, recv_s, recv_s
                            ));
                        }
                        self.indent -= 1;
                        self.writeln("end");
                        tmp
                    }
                    _ => String::new(),
                }
            }

            Type::Array(_, _) => match method {
                "len" => format!("#{}", recv_s),
                "is_empty" => format!("#{} == 0", recv_s),
                "iter" | "into_iter" => recv_s,
                _ => recv_s,
            },

            Type::HashMap(_, _) => match method {
                "insert" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let k = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    let v = args.get(1).map(|a| self.emit_expr(a)).unwrap_or_default();
                    let prev = self.fresh_tmp("prev");
                    self.writeln(&format!("local {} = {}[{}]", prev, recv_s, k));
                    self.writeln(&format!("{}[{}] = {}", recv_s, k, v));
                    format!("if {} ~= nil then _Some({}) else _NONE", prev, prev)
                }
                "get" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let k = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    let tmp = self.fresh_tmp("mget");
                    self.writeln(&format!("local {} = {}[{}]", tmp, recv_s, k));
                    format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp)
                }
                "remove" => {
                    self.prelude.option_some = true;
                    self.prelude.option_none = true;
                    let k = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    let tmp = self.fresh_tmp("mrem");
                    self.writeln(&format!("local {} = {}[{}]", tmp, recv_s, k));
                    self.writeln(&format!("{}[{}] = nil", recv_s, k));
                    format!("if {} ~= nil then _Some({}) else _NONE", tmp, tmp)
                }
                "contains_key" => {
                    let k = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("{}[{}] ~= nil", recv_s, k)
                }
                "clear" => format!("table.clear({})", recv_s),
                "len" => {
                    let tmp = self.fresh_tmp("mlen");
                    self.writeln(&format!("local {}: number = 0", tmp));
                    self.writeln(&format!("for _ in {} do {} += 1 end", recv_s, tmp));
                    tmp
                }
                "is_empty" => format!("next({}) == nil", recv_s),
                _ => "nil".into(),
            },

            Type::Option(_) => {
                self.prelude.option_type = true;
                match method {
                    "is_some" => format!("{}._tag == \"Some\"", recv_s),
                    "is_none" => format!("{}._tag == \"None\"", recv_s),
                    "unwrap" => {
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        self.writeln(&format!(
                            "if {}._tag == \"None\" then error(\"called `Option::unwrap()` on a `None` value\") end",
                            tmp
                        ));
                        format!("{}._0", tmp)
                    }
                    "expect" => {
                        let msg = args
                            .first()
                            .map(|a| self.emit_expr(a))
                            .unwrap_or_else(|| "\"expect failed\"".into());
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        self.writeln(&format!(
                            "if {}._tag == \"None\" then error({}) end",
                            tmp, msg
                        ));
                        format!("{}._0", tmp)
                    }
                    "unwrap_or" => {
                        let def = args
                            .first()
                            .map(|a| self.emit_expr(a))
                            .unwrap_or_else(|| "nil".into());
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!("if {}._tag == \"Some\" then {}._0 else {}", tmp, tmp, def)
                    }
                    "unwrap_or_else" => {
                        let f = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!("if {}._tag == \"Some\" then {}._0 else ({})()", tmp, tmp, f)
                    }
                    "map" => {
                        self.prelude.option_some = true;
                        self.prelude.option_none = true;
                        let f = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!(
                            "if {}._tag == \"Some\" then _Some(({})({}._0)) else _NONE",
                            tmp, f, tmp
                        )
                    }
                    "and_then" => {
                        self.prelude.option_none = true;
                        let f = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!(
                            "if {}._tag == \"Some\" then ({})({}._0) else _NONE",
                            tmp, f, tmp
                        )
                    }
                    "ok_or" => {
                        self.prelude.result_ok = true;
                        self.prelude.result_err = true;
                        let err = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        let tmp = self.fresh_tmp("opt");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!(
                            "if {}._tag == \"Some\" then _Ok({}._0) else _Err({})",
                            tmp, tmp, err
                        )
                    }
                    _ => recv_s,
                }
            }

            Type::Result(_, _) => {
                self.prelude.result_type = true;
                match method {
                    "is_ok" => format!("{}._tag == \"Ok\"", recv_s),
                    "is_err" => format!("{}._tag == \"Err\"", recv_s),
                    "unwrap" => {
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        self.writeln(&format!(
                            "if {}._tag == \"Err\" then error(\"called `Result::unwrap()` on an `Err`: \" .. tostring({}._0)) end",
                            tmp, tmp
                        ));
                        format!("{}._0", tmp)
                    }
                    "expect" => {
                        let msg = args
                            .first()
                            .map(|a| self.emit_expr(a))
                            .unwrap_or_else(|| "\"expect failed\"".into());
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        self.writeln(&format!(
                            "if {}._tag == \"Err\" then error({} .. \": \" .. tostring({}._0)) end",
                            tmp, msg, tmp
                        ));
                        format!("{}._0", tmp)
                    }
                    "unwrap_err" => {
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        self.writeln(&format!(
                            "if {}._tag == \"Ok\" then error(\"called `Result::unwrap_err()` on an `Ok`\") end",
                            tmp
                        ));
                        format!("{}._0", tmp)
                    }
                    "unwrap_or" => {
                        let def = args
                            .first()
                            .map(|a| self.emit_expr(a))
                            .unwrap_or_else(|| "nil".into());
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!("if {}._tag == \"Ok\" then {}._0 else {}", tmp, tmp, def)
                    }
                    "ok" => {
                        self.prelude.option_some = true;
                        self.prelude.option_none = true;
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!("if {}._tag == \"Ok\" then _Some({}._0) else _NONE", tmp, tmp)
                    }
                    "map" => {
                        self.prelude.result_ok = true;
                        let f = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!(
                            "if {}._tag == \"Ok\" then _Ok(({})({}._0)) else {}",
                            tmp, f, tmp, tmp
                        )
                    }
                    "map_err" => {
                        self.prelude.result_err = true;
                        let f = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                        let tmp = self.fresh_tmp("res");
                        self.writeln(&format!("local {} = {}", tmp, recv_s));
                        format!(
                            "if {}._tag == \"Err\" then _Err(({})({}._0)) else {}",
                            tmp, f, tmp, tmp
                        )
                    }
                    _ => recv_s,
                }
            }

            Type::Str => match method {
                "len" => format!("#{}", recv_s),
                "is_empty" => format!("#{} == 0", recv_s),
                "to_uppercase" => format!("string.upper({})", recv_s),
                "to_lowercase" => format!("string.lower({})", recv_s),
                "contains" => {
                    let sub = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("string.find({}, {}, 1, true) ~= nil", recv_s, sub)
                }
                "starts_with" => {
                    self.prelude.str_starts_with = true;
                    let p = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("_rs_str_starts_with({}, {})", recv_s, p)
                }
                "ends_with" => {
                    self.prelude.str_ends_with = true;
                    let s = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("_rs_str_ends_with({}, {})", recv_s, s)
                }
                "trim" => {
                    self.prelude.str_trim = true;
                    format!("_rs_str_trim({})", recv_s)
                }
                "split" => {
                    let sep = args
                        .first()
                        .map(|a| self.emit_expr(a))
                        .unwrap_or_else(|| "\" \"".into());
                    format!("string.split({}, {})", recv_s, sep)
                }
                "replace" => {
                    let from = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    let to = args.get(1).map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("(string.gsub({}, {}, {}))", recv_s, from, to)
                }
                "repeat" => {
                    let n = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "1".into());
                    format!("string.rep({}, {})", recv_s, n)
                }
                "push_str" => {
                    let s = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    self.writeln(&format!("{} ..= {}", recv_s, s));
                    String::new()
                }
                "parse" => {
                    self.prelude.str_parse = true;
                    format!("_rs_str_parse({})", recv_s)
                }
                "as_str" => recv_s,
                _ => recv_s,
            },

            t if t.is_numeric() => match method {
                "abs" => format!("math.abs({})", recv_s),
                "sqrt" => format!("math.sqrt({})", recv_s),
                "sin" => format!("math.sin({})", recv_s),
                "cos" => format!("math.cos({})", recv_s),
                "tan" => format!("math.tan({})", recv_s),
                "floor" => format!("math.floor({})", recv_s),
                "ceil" => format!("math.ceil({})", recv_s),
                "round" => format!("math.round({})", recv_s),
                "min" => {
                    let b = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("math.min({}, {})", recv_s, b)
                }
                "max" => {
                    let b = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("math.max({}, {})", recv_s, b)
                }
                "clamp" => {
                    let lo = args.first().map(|a| self.emit_expr(a)).unwrap_or_default();
                    let hi = args.get(1).map(|a| self.emit_expr(a)).unwrap_or_default();
                    format!("math.clamp({}, {}, {})", recv_s, lo, hi)
                }
                "powf" | "powi" => {
                    let e = args.first().map(|a| self.emit_expr_prec(a, 8)).unwrap_or_default();
                    format!("{} ^ {}", recv_s, e)
                }
                _ => recv_s,
            },

            _ => {
                let arg_s: Vec<String> = args.iter().map(|a| self.emit_expr(a)).collect();
                format!("{}:{}({})", recv_s, method, arg_s.join(", "))
            }
        }
    }

    pub(crate) fn emit_try_expr(&mut self, inner: &Expr, _span: Span) -> String {
        let ity = self.expr_type(inner).unwrap_or(Type::Unknown);
        let val = self.emit_expr(inner);
        let tmp = self.fresh_tmp("try");
        self.writeln(&format!("local {} = {}", tmp, val));

        match ity.deref_all() {
            Type::Option(_) => {
                self.prelude.option_none = true;
                self.writeln(&format!("if {}._tag == \"None\" then", tmp));
                self.indent += 1;
                self.emit_all_drops();
                self.writeln("return _NONE");
                self.indent -= 1;
                self.writeln("end");
            }
            _ => {
                self.prelude.result_err = true;
                self.writeln(&format!("if {}._tag == \"Err\" then", tmp));
                self.indent += 1;
                self.emit_all_drops();
                self.writeln(&format!("return _Err({}._0)", tmp));
                self.indent -= 1;
                self.writeln("end");
            }
        }
        format!("{}._0", tmp)
    }

    // ==================== MACROS & FORMAT ====================

    pub(crate) fn emit_macro_stmt(&mut self, name: &str, args: &[Expr]) {
        match name {
            "println" | "print" | "eprintln" => {
                if args.is_empty() {
                    self.writeln("print()");
                } else {
                    let s = self.emit_format_args(args);
                    self.writeln(&format!("print({})", s));
                }
            }
            "assert" => {
                let cond = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "true".into());
                if args.len() > 1 {
                    let msg = self.emit_format_args(&args[1..]);
                    self.writeln(&format!("assert({}, {})", cond, msg));
                } else {
                    self.writeln(&format!("assert({}, \"assertion failed\")", cond));
                }
            }
            "assert_eq" => {
                let a = args.first().map(|e| self.emit_expr(e)).unwrap_or_default();
                let b = args.get(1).map(|e| self.emit_expr(e)).unwrap_or_default();
                self.prelude.eq = true;
                self.prelude.to_str = true;
                let ta = self.fresh_tmp("lhs");
                let tb = self.fresh_tmp("rhs");
                self.writeln(&format!("local {} = {}", ta, a));
                self.writeln(&format!("local {} = {}", tb, b));
                self.writeln(&format!(
                    "if not _rs_eq({}, {}) then error(\"assertion `left == right` failed\\n  left: \" .. _rs_to_str({}) .. \"\\n right: \" .. _rs_to_str({})) end",
                    ta, tb, ta, tb
                ));
            }
            "assert_ne" => {
                let a = args.first().map(|e| self.emit_expr(e)).unwrap_or_default();
                let b = args.get(1).map(|e| self.emit_expr(e)).unwrap_or_default();
                self.prelude.eq = true;
                self.prelude.to_str = true;
                let ta = self.fresh_tmp("lhs");
                let tb = self.fresh_tmp("rhs");
                self.writeln(&format!("local {} = {}", ta, a));
                self.writeln(&format!("local {} = {}", tb, b));
                self.writeln(&format!(
                    "if _rs_eq({}, {}) then error(\"assertion `left != right` failed: both equal \" .. _rs_to_str({})) end",
                    ta, tb, ta
                ));
            }
            "panic" => {
                let msg = if args.is_empty() {
                    "\"explicit panic\"".to_string()
                } else {
                    self.emit_format_args(args)
                };
                self.writeln(&format!("error({})", msg));
            }
            "todo" => self.writeln("error(\"not yet implemented\")"),
            "unreachable" => self.writeln("error(\"entered unreachable code\")"),
            _ => {}
        }
    }

    pub(crate) fn emit_macro_expr(
        &mut self,
        name: &str,
        args: &[Expr],
        match_pat: Option<&Pattern>,
    ) -> String {
        match name {
            "format" => self.emit_format_args(args),
            "vec" => {
                let es: Vec<String> = args.iter().map(|a| self.emit_expr(a)).collect();
                format!("{{ {} }}", es.join(", "))
            }
            "vec_repeat" => {
                let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                let c = args.get(1).map(|a| self.emit_expr(a)).unwrap_or_else(|| "0".into());
                format!("table.create({}, {})", c, v)
            }
            "dbg" => {
                self.prelude.to_str = true;
                let v = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                let tmp = self.fresh_tmp("dbg");
                self.writeln(&format!("local {} = {}", tmp, v));
                self.writeln(&format!("print(\"[dbg] \" .. _rs_to_str({}))", tmp));
                tmp
            }
            "matches" => {
                let sv = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                let tmp = self.fresh_tmp("m");
                self.writeln(&format!("local {} = {}", tmp, sv));
                if let Some(pat) = match_pat {
                    self.pattern_condition(pat, &tmp)
                } else {
                    "false".into()
                }
            }
            "spawn" => {
                self.prelude.async_spawn = true;
                let body_s = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                format!("_rs_spawn(function() return {} end)", body_s)
            }
            "try_pcall" => {
                self.prelude.pcall = true;
                let body_s = args.first().map(|a| self.emit_expr(a)).unwrap_or_else(|| "nil".into());
                format!("_rs_pcall(function() return {} end)", body_s)
            }
            _ => {
                self.emit_macro_stmt(name, args);
                "nil".to_string()
            }
        }
    }

    pub(crate) fn emit_format_args(&mut self, args: &[Expr]) -> String {
        let Some(first) = args.first() else {
            return "\"\"".to_string();
        };
        let ExprKind::Str(template) = &first.kind else {
            let v = self.emit_expr(first);
            self.prelude.to_str = true;
            return format!("_rs_to_str({})", v);
        };
        if args.len() == 1 && !template.contains('{') {
            return quote_luau_string(template);
        }

        let mut luau_fmt = String::new();
        let mut fmt_args = Vec::new();
        let mut arg_idx = 1usize;
        let chars: Vec<char> = template.chars().collect();
        let mut i = 0usize;

        while i < chars.len() {
            if chars[i] == '{' {
                if i + 1 < chars.len() && chars[i + 1] == '{' {
                    luau_fmt.push('{');
                    i += 2;
                    continue;
                }
                let start = i + 1;
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                let spec: String = chars[start..i].iter().collect();
                i += 1;

                let arg_expr = args.get(arg_idx);
                arg_idx += 1;
                if let Some(ae) = arg_expr {
                    let rendered = self.emit_expr(ae);
                    let aty = self.expr_type(ae).map(|t| t.deref_all().clone());
                    if let Some(rest) = spec.strip_prefix(':') {
                        if rest == "?" || rest == "#?" {
                            luau_fmt.push_str("%s");
                            fmt_args.push(self.format_value_as_string(&rendered, aty.as_ref()));
                        } else if rest == "x" || rest == "X" {
                            luau_fmt.push_str(&format!("%{}", rest));
                            fmt_args.push(rendered);
                        } else if let Some(dot_idx) = rest.find('.') {
                            let width = rest[..dot_idx].trim_start_matches(['>', '<', '^']);
                            let prec = &rest[dot_idx + 1..];
                            luau_fmt.push_str(&format!("%{}.{}f", width, prec));
                            fmt_args.push(rendered);
                        } else {
                            luau_fmt.push_str("%s");
                            fmt_args.push(self.format_value_as_string(&rendered, aty.as_ref()));
                        }
                    } else {
                        luau_fmt.push_str("%s");
                        fmt_args.push(self.format_value_as_string(&rendered, aty.as_ref()));
                    }
                }
            } else if chars[i] == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
                luau_fmt.push('}');
                i += 2;
            } else if chars[i] == '%' {
                luau_fmt.push_str("%%");
                i += 1;
            } else {
                luau_fmt.push(chars[i]);
                i += 1;
            }
        }

        if fmt_args.is_empty() {
            quote_luau_string(&luau_fmt)
        } else {
            format!(
                "string.format({}, {})",
                quote_luau_string(&luau_fmt),
                fmt_args.join(", ")
            )
        }
    }

    fn format_value_as_string(&mut self, expr_s: &str, ty: Option<&Type>) -> String {
        if let Some(t) = ty {
            match t {
                Type::Str => return expr_s.to_string(),
                Type::Struct(sname, _) | Type::Enum(sname, _) => {
                    let key = format!("{}__debug_str", sname);
                    if self.types.methods.contains_key(&(sname.clone(), "debug_str".to_string()))
                        && self.is_fn_reachable(&key)
                    {
                        return format!("{}__debug_str({})", sname, expr_s);
                    }
                }
                t if t.is_numeric() || *t == Type::Bool => {
                    return format!("tostring({})", expr_s);
                }
                _ => {}
            }
        }
        self.prelude.to_str = true;
        format!("_rs_to_str({})", expr_s)
    }
}

fn format_plus_one(idx_expr: &Expr, idx_s: &str) -> String {
    if let ExprKind::Int(n, _) = idx_expr.kind {
        return format!("{}", i128::from(n) + 1);
    }
    if is_atomic_expr(idx_expr) {
        format!("{} + 1", idx_s)
    } else {
        format!("({}) + 1", idx_s)
    }
}
