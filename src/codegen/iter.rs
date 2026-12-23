use crate::ast::{Expr, ExprKind};
use crate::optimize::{FusedIterPlan, IterConsumer, IterSource, IterStage};
use crate::types::{PackedPrim, Type};

use super::{format_minus_one, is_simple_inline_expr, restore_rename, LuauCodegen};

impl<'a> LuauCodegen<'a> {
    fn iter_bound(&mut self, expr: &Expr, capture: bool) -> String {
        let value = self.emit_expr(expr);
        if !capture && matches!(expr.kind, ExprKind::Int(..)) {
            return value;
        }
        let bound = self.fresh_tmp("bound");
        self.writeln(&format!("local {}: number = {}", bound, value));
        bound
    }

    fn iter_step(&mut self, expr: &Expr) -> String {
        let value = self.emit_expr(expr);
        if matches!(expr.kind, ExprKind::Int(n, _) if n > 0) {
            return value;
        }
        let step = self.fresh_tmp("stride");
        self.writeln(&format!("local {step}: number = {value}"));
        self.writeln(&format!(
            "assert({step} > 0 and {step} % 1 == 0, \"step_by requires a positive integer\")"
        ));
        step
    }

    fn iter_stride(&mut self, stages: &mut &[IterStage], base: i64) -> String {
        if base != 1 {
            return format!(", {base}");
        }
        if let [IterStage::StepBy(n), remaining @ ..] = *stages {
            *stages = remaining;
            return format!(", {}", self.iter_step(n));
        }
        String::new()
    }

    /// Emits a zero-cost fused iterator pipeline as ONE flat, native Luau `for` loop:
    /// - Zero intermediate arrays
    /// - Zero closures
    /// - Zero redundant `local _src = x` copies
    /// - Clean negated filter checks (`if x % 2 ~= 0 then continue end`)
    /// - Inlines trivial final `.map()` expressions directly into `.sum()` / `.collect()`!
    pub(crate) fn emit_fused_iter(
        &mut self,
        plan: &FusedIterPlan,
        target: Option<&str>,
        result_ty: &Type,
    ) {
        if self.opts.opt_level == crate::optimize::OptLevel::O3 {
            if let Some(n) = plan.static_reduction() {
                if let Some(t) = target {
                    self.writeln(&format!("local {}: number = {}", t, n));
                }
                return;
            }
        }
        if self.opts.annotate && !self.opts.minify {
            self.writeln("-- [rsluau] zero-cost fused iterator (1 flat loop, 0 closures/tables)");
        }
        let mut stages = plan.stages.as_slice();
        let mut item_expr = self.fresh_tmp("it");
        let (header, load) = match &plan.source {
            IterSource::Range {
                start,
                end,
                inclusive,
                step,
            } => {
                let empty = matches!((&start.kind, &end.kind),
                    (ExprKind::Int(a, _), ExprKind::Int(b, _)) if a > b || (!inclusive && a == b));
                let start = self.iter_bound(start, empty);
                let upper = self.iter_bound(end, false);
                let last = if *inclusive {
                    upper
                } else {
                    format_minus_one(end, &upper)
                };
                let stride = self.iter_stride(&mut stages, *step);
                (
                    format!("for {} = {}, {}{} do", item_expr, start, last, stride),
                    None,
                )
            }
            IterSource::Slice {
                expr,
                is_buffer_vec,
                elem_ty,
            } => {
                let mut src = self.emit_expr(expr);
                if !matches!(expr.kind, ExprKind::Ident(_)) || target == Some(src.as_str()) {
                    let tmp = self.fresh_tmp("src");
                    self.writeln(&format!("local {} = {}", tmp, src));
                    src = tmp;
                }
                let stride = self.iter_stride(&mut stages, 1);
                let idx = self.fresh_tmp("i");
                if *is_buffer_vec {
                    let read = if let Some(prim) = PackedPrim::from_type(elem_ty) {
                        self.prelude.bufvec_type = true;
                        let buf = self.fresh_tmp("buf");
                        self.writeln(&format!("local {}: buffer = {}.buf", buf, src));
                        let (sz, _) = prim.size_align();
                        format!("{}({}, {} * {})", prim.luau_read_fn(), buf, idx, sz)
                    } else {
                        self.prelude.bufvec_get_struct = true;
                        format!("_rs_bufvec_get_struct({}, {})", src, idx)
                    };
                    (
                        format!("for {} = 0, {}.len - 1{} do", idx, src, stride),
                        Some(read),
                    )
                } else {
                    (
                        format!("for {} = 1, #{}{} do", idx, src, stride),
                        Some(format!("{}[{}]", src, idx)),
                    )
                }
            }
        };
        let mut counters = Vec::with_capacity(stages.len());
        let mut exhausted = Vec::new();
        for stage in stages {
            let mut stride = String::new();
            let (counter, value) = match stage {
                IterStage::Skip(n) => (self.fresh_tmp("skip"), self.emit_expr(n)),
                IterStage::StepBy(n) => {
                    stride = self.iter_step(n);
                    (self.fresh_tmp("gap"), "0".to_string())
                }
                IterStage::Take(n) => {
                    let remaining = self.fresh_tmp("take");
                    exhausted.push(format!("{} <= 0", remaining));
                    (remaining, self.emit_expr(n))
                }
                IterStage::Enumerate => (self.fresh_tmp("enum"), "0".to_string()),
                _ => {
                    counters.push((String::new(), stride));
                    continue;
                }
            };
            self.writeln(&format!("local {}: number = {}", counter, value));
            counters.push((counter, stride));
        }
        let acc_var = target.map(str::to_owned).or_else(|| {
            (!matches!(
                plan.consumer,
                IterConsumer::ForEach { .. } | IterConsumer::For { .. }
            ))
            .then(|| self.fresh_tmp("discard"))
        });

        match &plan.consumer {
            IterConsumer::Sum | IterConsumer::Count => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("local {}: number = 0", t));
                }
            }
            IterConsumer::Product => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("local {}: number = 1", t));
                }
            }
            IterConsumer::Collect => {
                if let Some(t) = &acc_var {
                    let ltype = self.luau_type(result_ty);
                    if ltype != "any" && ltype != "()" {
                        self.writeln(&format!("local {}: {} = {{}}", t, ltype));
                    } else {
                        self.writeln(&format!("local {} = {{}}", t));
                    }
                }
            }
            IterConsumer::Fold { init, .. } => {
                let iv = self.emit_expr(init);
                if let Some(t) = &acc_var {
                    self.writeln(&format!("local {} = {}", t, iv));
                }
            }
            IterConsumer::Any { .. } => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("local {}: boolean = false", t));
                }
            }
            IterConsumer::All { .. } => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("local {}: boolean = true", t));
                }
            }
            IterConsumer::Find { .. } | IterConsumer::Min | IterConsumer::Max => {
                self.prelude.option_none = true;
                self.prelude.option_some = true;
                if let Some(t) = &acc_var {
                    let ltype = self.luau_type(result_ty);
                    if ltype != "any" && ltype != "()" {
                        self.writeln(&format!("local {}: {} = _NONE", t, ltype));
                    } else {
                        self.writeln(&format!("local {} = _NONE", t));
                    }
                }
            }
            IterConsumer::ForEach { .. } => {}
            IterConsumer::For { label, .. } => {
                let flag = label.as_ref().map(|name| {
                    let flag = self.fresh_tmp(&format!("brk_{name}"));
                    self.writeln(&format!("local {flag}: boolean = false"));
                    flag
                });
                self.loop_result_var.push(None);
                self.loop_labels.push((label.clone(), flag));
            }
        }

        self.writeln(&header);
        self.indent += 1;
        if !exhausted.is_empty() {
            self.writeln(&format!("if {} then break end", exhausted.join(" or ")));
        }
        if let Some(value) = load {
            self.writeln(&format!("local {} = {}", item_expr, value));
        }

        // Adapter stages (with inline-map optimization for final simple `.map()`)
        let stage_count = stages.len();
        let can_inline_final_map = matches!(
            plan.consumer,
            IterConsumer::Sum | IterConsumer::Product | IterConsumer::Collect
        );

        for (s_idx, stage) in stages.iter().enumerate() {
            let (counter, stride) = &counters[s_idx];
            match stage {
                IterStage::Skip(_) | IterStage::StepBy(_) => {
                    self.writeln(&format!(
                        "if {counter} > 0 then {counter} -= 1; continue end"
                    ));
                    if matches!(stage, IterStage::StepBy(_)) {
                        self.writeln(&format!("{counter} = {stride} - 1"));
                    }
                }
                IterStage::Take(_) => {
                    self.writeln(&format!("{counter} -= 1"));
                }
                IterStage::Filter { param, pred } => {
                    let prev = self.var_renames.insert(param.clone(), item_expr.clone());
                    let neg_cond = self.emit_negated_cond(pred);
                    restore_rename(&mut self.var_renames, param, prev);
                    self.writeln(&format!("if {} then continue end", neg_cond));
                }
                IterStage::Map { param, body } => {
                    let prev = self.var_renames.insert(param.clone(), item_expr.clone());
                    let mapped = self.emit_expr(body);
                    restore_rename(&mut self.var_renames, param, prev);
                    let is_last_stage = s_idx + 1 == stage_count;
                    if is_last_stage && can_inline_final_map && is_simple_inline_expr(body) {
                        item_expr = mapped;
                    } else {
                        let next_item = self.fresh_tmp("map");
                        self.writeln(&format!("local {} = {}", next_item, mapped));
                        item_expr = next_item;
                    }
                }
                IterStage::Enumerate => {
                    let next_item = self.fresh_tmp("en");
                    self.writeln(&format!(
                        "local {} = {{ _0 = {}, _1 = {} }}",
                        next_item, counter, item_expr
                    ));
                    self.writeln(&format!("{counter} += 1"));
                    item_expr = next_item;
                }
            }
        }

        // Terminal consumer
        match &plan.consumer {
            IterConsumer::Sum => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("{} += {}", t, item_expr));
                }
            }
            IterConsumer::Product => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("{} *= {}", t, item_expr));
                }
            }
            IterConsumer::Count => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("{} += 1", t));
                }
            }
            IterConsumer::Collect => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!("table.insert({}, {})", t, item_expr));
                }
            }
            IterConsumer::Fold {
                acc_param,
                item_param,
                body,
                ..
            } => {
                if let Some(t) = &acc_var {
                    let prev_a = self.var_renames.insert(acc_param.clone(), t.clone());
                    let prev_i = self
                        .var_renames
                        .insert(item_param.clone(), item_expr.clone());
                    let res = self.emit_expr(body);
                    restore_rename(&mut self.var_renames, item_param, prev_i);
                    restore_rename(&mut self.var_renames, acc_param, prev_a);
                    self.writeln(&format!("{} = {}", t, res));
                }
            }
            IterConsumer::Any { param, pred } => {
                let prev = self.var_renames.insert(param.clone(), item_expr.clone());
                let cond = self.emit_expr(pred);
                restore_rename(&mut self.var_renames, param, prev);
                if let Some(t) = &acc_var {
                    self.writeln(&format!("if {} then {} = true; break end", cond, t));
                }
            }
            IterConsumer::All { param, pred } => {
                let prev = self.var_renames.insert(param.clone(), item_expr.clone());
                let neg = self.emit_negated_cond(pred);
                restore_rename(&mut self.var_renames, param, prev);
                if let Some(t) = &acc_var {
                    self.writeln(&format!("if {} then {} = false; break end", neg, t));
                }
            }
            IterConsumer::Find { param, pred } => {
                let prev = self.var_renames.insert(param.clone(), item_expr.clone());
                let cond = self.emit_expr(pred);
                restore_rename(&mut self.var_renames, param, prev);
                if let Some(t) = &acc_var {
                    self.writeln(&format!(
                        "if {} then {} = _Some({}); break end",
                        cond, t, item_expr
                    ));
                }
            }
            IterConsumer::For { pat, body, .. } => {
                self.emit_pattern_bindings(pat, &item_expr, true);
                self.emit_block_body(body, None);
            }
            IterConsumer::ForEach { param, body } => {
                let prev = self.var_renames.insert(param.clone(), item_expr.clone());
                self.emit_expr_as_stmt(body);
                restore_rename(&mut self.var_renames, param, prev);
            }
            IterConsumer::Min => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!(
                        "if {}._tag == \"None\" or {} < {}._0 then {} = _Some({}) end",
                        t, item_expr, t, t, item_expr
                    ));
                }
            }
            IterConsumer::Max => {
                if let Some(t) = &acc_var {
                    self.writeln(&format!(
                        "if {}._tag == \"None\" or {} > {}._0 then {} = _Some({}) end",
                        t, item_expr, t, t, item_expr
                    ));
                }
            }
        }

        self.indent -= 1;
        self.writeln("end");
        if matches!(plan.consumer, IterConsumer::For { .. }) {
            self.loop_labels.pop();
            self.loop_result_var.pop();
            self.propagate_outer_break_checks();
        }
    }
}
