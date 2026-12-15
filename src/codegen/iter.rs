use crate::ast::ExprKind;
use crate::optimize::{FusedIterPlan, IterConsumer, IterSource, IterStage};
use crate::types::{PackedPrim, Type};

use super::{format_minus_one, is_simple_inline_expr, restore_rename, LuauCodegen};

impl<'a> LuauCodegen<'a> {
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
        if self.opts.annotate && !self.opts.minify {
            self.writeln("-- [rsluau] zero-cost fused iterator (1 flat loop, 0 closures/tables)");
        }
        let acc_var = target.map(|s| s.to_string());
        let has_take = plan.stages.iter().any(|s| matches!(s, IterStage::Take(_)));
        let has_skip = plan.stages.iter().any(|s| matches!(s, IterStage::Skip(_)));
        let has_enum = plan.stages.iter().any(|s| matches!(s, IterStage::Enumerate));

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
        }

        let skip_var = if has_skip {
            let v = self.fresh_tmp("skip");
            self.writeln(&format!("local {}: number = 0", v));
            Some(v)
        } else {
            None
        };
        let take_var = if has_take {
            let v = self.fresh_tmp("taken");
            self.writeln(&format!("local {}: number = 0", v));
            Some(v)
        } else {
            None
        };
        let enum_var = if has_enum {
            let v = self.fresh_tmp("enum");
            self.writeln(&format!("local {}: number = 0", v));
            Some(v)
        } else {
            None
        };

        // Loop header
        let mut item_expr = self.fresh_tmp("it");
        match &plan.source {
            IterSource::Range {
                start,
                end,
                inclusive,
            } => {
                let s = self.emit_expr(start);
                let e = self.emit_expr(end);
                if *inclusive {
                    self.writeln(&format!("for {} = {}, {} do", item_expr, s, e));
                } else {
                    self.writeln(&format!("for {} = {}, {} do", item_expr, s, format_minus_one(end, &e)));
                }
                self.indent += 1;
            }
            IterSource::Slice {
                expr,
                is_buffer_vec,
                elem_ty,
            } => {
                let src = self.emit_expr(expr);
                let src_var = if matches!(expr.kind, ExprKind::Ident(_)) {
                    src
                } else {
                    let tmp = self.fresh_tmp("src");
                    self.writeln(&format!("local {} = {}", tmp, src));
                    tmp
                };
                let idx_var = self.fresh_tmp("i");
                if *is_buffer_vec {
                    self.prelude.bufvec_type = true;
                    let buf_var = self.fresh_tmp("buf");
                    self.writeln(&format!("local {}: buffer = {}.buf", buf_var, src_var));
                    self.writeln(&format!("for {} = 0, {}.len - 1 do", idx_var, src_var));
                    self.indent += 1;
                    if let Some(prim) = PackedPrim::from_type(elem_ty) {
                        let (sz, _) = prim.size_align();
                        self.writeln(&format!(
                            "local {} = {}({}, {} * {})",
                            item_expr,
                            prim.luau_read_fn(),
                            buf_var,
                            idx_var,
                            sz
                        ));
                    } else {
                        self.prelude.bufvec_get_struct = true;
                        self.writeln(&format!(
                            "local {} = _rs_bufvec_get_struct({}, {})",
                            item_expr, src_var, idx_var
                        ));
                    }
                } else {
                    self.writeln(&format!("for {} = 1, #{} do", idx_var, src_var));
                    self.indent += 1;
                    self.writeln(&format!("local {} = {}[{}]", item_expr, src_var, idx_var));
                }
            }
        }

        // Adapter stages (with inline-map optimization for final simple `.map()`)
        let stage_count = plan.stages.len();
        let can_inline_final_map = matches!(
            plan.consumer,
            IterConsumer::Sum | IterConsumer::Product | IterConsumer::Collect
        );

        for (s_idx, stage) in plan.stages.iter().enumerate() {
            match stage {
                IterStage::Skip(n_expr) => {
                    let nv = self.emit_expr(n_expr);
                    let sv = skip_var.as_ref().unwrap();
                    self.writeln(&format!("if {} < {} then {} += 1; continue end", sv, nv, sv));
                }
                IterStage::Take(n_expr) => {
                    let nv = self.emit_expr(n_expr);
                    let tv = take_var.as_ref().unwrap();
                    self.writeln(&format!("if {} >= {} then break end", tv, nv));
                    self.writeln(&format!("{} += 1", tv));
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
                    let ev = enum_var.as_ref().unwrap();
                    let next_item = self.fresh_tmp("en");
                    self.writeln(&format!(
                        "local {} = {{ _0 = {}, _1 = {} }}",
                        next_item, ev, item_expr
                    ));
                    self.writeln(&format!("{} += 1", ev));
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
                    let prev_i = self.var_renames.insert(item_param.clone(), item_expr.clone());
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
    }
}
