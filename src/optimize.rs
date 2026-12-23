use std::collections::{HashMap, HashSet, VecDeque};

use crate::ast::*;
use crate::span::Span;
use crate::typecheck::type_owner_name;
use crate::types::{Type, TypeTable};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OptLevel {
    O0 = 0,
    O1 = 1,
    O2 = 2,
    O3 = 3,
}

impl OptLevel {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "0" | "O0" | "o0" => Some(Self::O0),
            "1" | "O1" | "o1" => Some(Self::O1),
            "2" | "O2" | "o2" => Some(Self::O2),
            "3" | "O3" | "o3" => Some(Self::O3),
            _ => None,
        }
    }

    pub fn as_num(&self) -> u8 {
        *self as u8
    }
}

#[derive(Debug, Clone)]
pub enum IterSource {
    Range {
        start: Expr,
        end: Expr,
        inclusive: bool,
        step: i64,
    },
    Slice {
        expr: Expr,
        is_buffer_vec: bool,
        elem_ty: Type,
    },
}

#[derive(Debug, Clone)]
pub enum IterStage {
    Filter { param: String, pred: Expr },
    Map { param: String, body: Expr },
    Enumerate,
    Take(Expr),
    Skip(Expr),
    StepBy(Expr),
}

#[derive(Debug, Clone)]
pub enum IterConsumer {
    Sum,
    Product,
    Count,
    Collect,
    Fold {
        init: Expr,
        acc_param: String,
        item_param: String,
        body: Expr,
    },
    Any { param: String, pred: Expr },
    All { param: String, pred: Expr },
    Find { param: String, pred: Expr },
    ForEach { param: String, body: Expr },
    For { label: Option<String>, pat: Pattern, body: Block },
    Min,
    Max,
}

#[derive(Debug, Clone)]
pub struct FusedIterPlan {
    pub source: IterSource,
    pub stages: Vec<IterStage>,
    pub consumer: IterConsumer,
}

fn small_int(expr: &Expr) -> Option<i64> {
    match expr.kind {
        ExprKind::Int(n, _) if i32::try_from(n).is_ok() => Some(n),
        _ => None,
    }
}

fn divisibility_filter(param: &str, pred: &Expr) -> Option<i64> {
    let ExprKind::Binary { op: BinOp::Eq, left, right } = &pred.kind else {
        return None;
    };
    let rem = if small_int(right) == Some(0) {
        left
    } else if small_int(left) == Some(0) {
        right
    } else {
        return None;
    };
    let ExprKind::Binary { op: BinOp::Rem, left, right } = &rem.kind else {
        return None;
    };
    if !matches!(&left.kind, ExprKind::Ident(name) if name == param) {
        return None;
    }
    small_int(right).filter(|n| *n > 0)
}

impl FusedIterPlan {
    fn bounds(&self) -> Option<(i64, i64, i64)> {
        let IterSource::Range { start, end, inclusive, step } = &self.source else {
            return None;
        };
        Some((small_int(start)?, small_int(end)? - i64::from(!inclusive), *step))
    }

    fn specialize_range(&mut self) -> bool {
        let Some((mut first, mut last, mut stride)) = self.bounds() else {
            return false;
        };
        let mut consumed = 0;
        for stage in &self.stages {
            if first > last {
                break;
            }
            match stage {
                IterStage::Filter { param, pred } if stride == 1 => {
                    let Some(k) = divisibility_filter(param, pred) else {
                        break;
                    };
                    stride = k;
                    first += (-first).rem_euclid(k);
                }
                IterStage::StepBy(n) => {
                    let Some(next) = small_int(n)
                        .filter(|n| *n > 0)
                        .and_then(|n| stride.checked_mul(n))
                        .filter(|step| i32::try_from(*step).is_ok())
                    else {
                        break;
                    };
                    stride = next;
                }
                IterStage::Skip(n) => {
                    let Some(skip) = small_int(n).filter(|n| *n >= 0) else {
                        break;
                    };
                    first += skip * stride;
                }
                IterStage::Take(n) => {
                    let Some(take) = small_int(n).filter(|n| *n >= 0) else {
                        break;
                    };
                    last = last.min(first + (take - 1) * stride);
                }
                _ => break,
            }
            consumed += 1;
        }
        if consumed == 0 {
            return false;
        }
        if first > last {
            (first, last) = (0, -1);
        }
        if let IterSource::Range { start, end, inclusive, step } = &mut self.source {
            start.kind = ExprKind::Int(first, None);
            end.kind = ExprKind::Int(last, None);
            *inclusive = true;
            *step = stride;
        }
        self.stages.drain(..consumed);
        true
    }

    pub(crate) fn static_reduction(&self) -> Option<i64> {
        if !self.stages.is_empty() {
            return None;
        }
        let (first, last, step) = self.bounds()?;
        let count = if first > last { 0 } else { (last - first) / step + 1 };
        match self.consumer {
            IterConsumer::Count => Some(count),
            IterConsumer::Sum if count == 0 => Some(0),
            IterConsumer::Sum => {
                let final_value = first + (count - 1) * step;
                let max_abs = first.abs().max(final_value.abs());
                if count.checked_mul(max_abs)? >= 1 << 53 {
                    return None;
                }
                Some((first + final_value) * count / 2)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MonomorphizedFn {
    pub mangled_name: String,
    pub decl: FnDecl,
    pub subst: HashMap<String, Type>,
}

/// Hoisted buffer & byte-offset info for tight `for i in 0..bv.len()` loops
/// accessing `bv[i].field` repeatedly on a `BufferVec<PackedStruct>`.
#[derive(Debug, Clone)]
pub struct LoopBufferHoist {
    pub bv_name: String,
    pub index_var: String,
    pub stride: usize,
    pub buf_local: String,
    pub off_local: String,
}

#[derive(Debug, Default)]
pub struct OptimizationInfo {
    /// Span of generic call -> mangled specialized function name
    pub generic_call_targets: HashMap<Span, String>,
    /// Monomorphized concrete functions to emit
    pub monomorphized_fns: Vec<MonomorphizedFn>,
    /// Span of iterator consumer expression -> zero-cost fused loop plan
    pub fused_iters: HashMap<Span, FusedIterPlan>,
    /// Span of `for` loop -> hoisted BufferVec locals (`_buf`, `_off`)
    pub loop_hoists: HashMap<Span, Vec<LoopBufferHoist>>,
    /// Reachable function keys after Dead-Code Elimination (`None` when DCE disabled at `-O0`)
    pub reachable_fns: Option<HashSet<String>>,
    /// Const values folded at compile time
    pub const_ints: HashMap<String, i64>,
    pub const_floats: HashMap<String, f64>,
    /// Moved vars per function (so RAII Drop skips moved values)
    pub moved_vars_per_fn: HashMap<String, HashSet<String>>,
    /// Optimization telemetry stats
    pub stats: OptStats,
}

#[derive(Debug, Default, Clone)]
pub struct OptStats {
    pub constants_folded: usize,
    pub generics_monomorphized: usize,
    pub iterators_fused: usize,
    pub packed_structs: usize,
    pub dead_fns_eliminated: usize,
    pub loops_hoisted: usize,
    pub ranges_specialized: usize,
}

pub fn optimize_program(
    program: &mut Program,
    types: &TypeTable,
    moved_vars_per_fn: HashMap<String, HashSet<String>>,
    opt_level: OptLevel,
    is_module: bool,
) -> OptimizationInfo {
    let mut info = OptimizationInfo {
        moved_vars_per_fn,
        ..Default::default()
    };
    info.stats.packed_structs = types.packed_layouts.len();

    // 1. Collect scalar constants & fold constant expressions (O1+)
    let propagate_consts = (opt_level >= OptLevel::O2).then_some(&types.const_refs);
    if opt_level >= OptLevel::O1 {
        for item in &mut program.items {
            if let Item::Const(c) = item {
                fold_expr(
                    &mut c.value,
                    &info.const_ints,
                    &info.const_floats,
                    propagate_consts,
                    &mut info.stats.constants_folded,
                );
                match c.value.kind {
                    ExprKind::Int(v, _) => {
                        info.const_ints.insert(c.name.clone(), v);
                    }
                    ExprKind::Float(v, _) => {
                        info.const_floats.insert(c.name.clone(), v);
                    }
                    _ => {}
                }
            }
        }

        // 2. Fold, simplify algebra, and eliminate dead constant branches across bodies
        for item in &mut program.items {
            match item {
                Item::Fn(f) => {
                    if let Some(body) = &mut f.body {
                        fold_block(
                            body,
                            &info.const_ints,
                            &info.const_floats,
                            propagate_consts,
                            &mut info.stats.constants_folded,
                        );
                    }
                }
                Item::Impl(imp) => {
                    for m in &mut imp.methods {
                        if let Some(body) = &mut m.body {
                            fold_block(
                                body,
                                &info.const_ints,
                                &info.const_floats,
                                propagate_consts,
                                &mut info.stats.constants_folded,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // 3. Monomorphize generic functions for every concrete call instantiation
    let mut generic_fn_decls: HashMap<String, FnDecl> = HashMap::new();
    for item in &program.items {
        if let Item::Fn(f) = item {
            if !f.generics.is_empty() {
                generic_fn_decls.insert(f.name.clone(), f.clone());
            }
        }
    }

    let mut emitted_mangled: HashSet<String> = HashSet::new();
    let mut sorted_calls: Vec<(Span, (String, Vec<Type>))> = types
        .generic_calls
        .iter()
        .map(|(s, v)| (*s, v.clone()))
        .collect();
    sorted_calls.sort_by_key(|(sp, _)| (sp.file_id, sp.start));

    for (span, (fname, concrete_args)) in sorted_calls {
        let Some(orig) = generic_fn_decls.get(&fname) else {
            continue;
        };
        let suffix: Vec<String> = concrete_args.iter().map(|t| t.mangle()).collect();
        let mangled = format!("{}__{}", fname, suffix.join("_"));
        info.generic_call_targets.insert(span, mangled.clone());

        if emitted_mangled.insert(mangled.clone()) {
            let mut subst = HashMap::new();
            for (gp, arg) in orig.generics.iter().zip(concrete_args.iter()) {
                subst.insert(gp.name.clone(), arg.clone());
            }
            let mut spec = orig.clone();
            spec.name = mangled.clone();
            spec.generics.clear();
            for p in &mut spec.params {
                subst_type_expr(&mut p.ty, &subst);
            }
            if let Some(ret) = &mut spec.ret_ty {
                subst_type_expr(ret, &subst);
            }
            info.monomorphized_fns.push(MonomorphizedFn {
                mangled_name: mangled,
                decl: spec,
                subst,
            });
            info.stats.generics_monomorphized += 1;
        }
    }

    // 4. Detect & plan zero-cost Iterator Fusion pipelines
    for item in &program.items {
        match item {
            Item::Fn(f) => {
                if let Some(body) = &f.body {
                    detect_fused_iters_in_block(body, types, &mut info);
                }
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    if let Some(body) = &m.body {
                        detect_fused_iters_in_block(body, types, &mut info);
                    }
                }
            }
            _ => {}
        }
    }
    for mf in &info.monomorphized_fns.clone() {
        if let Some(body) = &mf.decl.body {
            detect_fused_iters_in_block(body, types, &mut info);
        }
    }

    if opt_level >= OptLevel::O3 {
        for plan in info.fused_iters.values_mut() {
            if plan.specialize_range() || plan.static_reduction().is_some() {
                info.stats.ranges_specialized += 1;
            }
        }
    }

    // 5. Loop BufferVec hoisting (O2): hoist `bv.buf` and `i * STRIDE` in hot loops!
    if opt_level >= OptLevel::O2 {
        for item in &program.items {
            match item {
                Item::Fn(f) => {
                    if let Some(body) = &f.body {
                        analyze_loop_hoists_in_block(body, types, &mut info);
                    }
                }
                Item::Impl(imp) => {
                    for m in &imp.methods {
                        if let Some(body) = &m.body {
                            analyze_loop_hoists_in_block(body, types, &mut info);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // 6. Dead-Code Elimination (O1+): prune unreachable functions & unused #[derive] methods!
    if opt_level >= OptLevel::O1 {
        let (reachable, eliminated) = compute_reachable_functions(program, types, &info, is_module);
        info.reachable_fns = Some(reachable);
        info.stats.dead_fns_eliminated = eliminated;
    }

    info
}

// ==================== DEAD-CODE ELIMINATION (CALL GRAPH) ====================

fn compute_reachable_functions(
    program: &Program,
    types: &TypeTable,
    info: &OptimizationInfo,
    is_module: bool,
) -> (HashSet<String>, usize) {
    // Map fn_key -> (&Block, Option<owner>, subst)
    let mut fn_bodies: HashMap<String, (&Block, Option<String>, HashMap<String, Type>)> =
        HashMap::new();
    let mut all_keys: Vec<String> = Vec::new();
    let mut roots: Vec<String> = Vec::new();
    let mut has_main = false;

    for item in &program.items {
        match item {
            Item::Fn(f) if f.generics.is_empty() => {
                if let Some(body) = &f.body {
                    all_keys.push(f.name.clone());
                    fn_bodies.insert(f.name.clone(), (body, None, HashMap::new()));
                    if f.name == "main" {
                        has_main = true;
                        roots.push(f.name.clone());
                    } else if is_module && f.is_pub {
                        roots.push(f.name.clone());
                    }
                }
            }
            Item::Impl(imp) => {
                let owner = match &imp.target_ty {
                    TypeExpr::Path { segments, .. } => segments.last().cloned().unwrap_or_default(),
                    _ => String::new(),
                };
                for m in &imp.methods {
                    if let Some(body) = &m.body {
                        let key = format!("{}__{}", owner, m.name);
                        all_keys.push(key.clone());
                        fn_bodies.insert(key, (body, Some(owner.clone()), HashMap::new()));
                    }
                }
            }
            _ => {}
        }
    }

    for mf in &info.monomorphized_fns {
        if let Some(body) = &mf.decl.body {
            all_keys.push(mf.mangled_name.clone());
            fn_bodies.insert(mf.mangled_name.clone(), (body, None, mf.subst.clone()));
        }
    }

    // If neither module mode nor `main` exists, keep all top-level functions as roots
    if roots.is_empty() && !has_main {
        for item in &program.items {
            if let Item::Fn(f) = item {
                if f.generics.is_empty() {
                    roots.push(f.name.clone());
                }
            }
        }
    }

    let mut reachable: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for r in roots {
        if reachable.insert(r.clone()) {
            queue.push_back(r);
        }
    }

    while let Some(cur) = queue.pop_front() {
        let Some((body, owner, subst)) = fn_bodies.get(&cur) else {
            continue;
        };
        let mut refs = HashSet::new();
        collect_fn_refs_in_block(body, types, info, owner.as_deref(), subst, &mut refs);
        for target in refs {
            if fn_bodies.contains_key(&target) && reachable.insert(target.clone()) {
                queue.push_back(target);
            }
        }
    }

    let eliminated = all_keys.iter().filter(|k| !reachable.contains(*k)).count();
    (reachable, eliminated)
}

fn collect_fn_refs_in_block(
    block: &Block,
    types: &TypeTable,
    info: &OptimizationInfo,
    owner: Option<&str>,
    subst: &HashMap<String, Type>,
    out: &mut HashSet<String>,
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { init: Some(e), .. } => {
                // Any Drop type created as a local calls `Owner__drop` at scope exit
                if let Some(ty) = types.expr_types.get(&e.span) {
                    let concrete = ty.substitute(subst);
                    let tn = type_owner_name(&concrete);
                    if types.drop_types.contains(&tn) {
                        out.insert(format!("{}__drop", tn));
                    }
                }
                collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            }
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => {
                collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            }
            Stmt::Item(item) => {
                if let Item::Fn(f) = item.as_ref() {
                    if let Some(b) = &f.body {
                        collect_fn_refs_in_block(b, types, info, owner, subst, out);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(t) = &block.tail {
        collect_fn_refs_in_expr(t, types, info, owner, subst, out);
    }
}

fn collect_fn_refs_in_expr(
    expr: &Expr,
    types: &TypeTable,
    info: &OptimizationInfo,
    owner: Option<&str>,
    subst: &HashMap<String, Type>,
    out: &mut HashSet<String>,
) {
    if let Some(mangled) = info.generic_call_targets.get(&expr.span) {
        out.insert(mangled.clone());
    }

    match &expr.kind {
        ExprKind::Ident(n) => {
            out.insert(n.clone());
        }
        ExprKind::Path(segs, _) => {
            if segs.len() == 2 {
                let lhs = if segs[0] == "Self" {
                    owner.unwrap_or("Self")
                } else {
                    segs[0].as_str()
                };
                out.insert(format!("{}__{}", lhs, segs[1]));
            } else if let Some(last) = segs.last() {
                out.insert(last.clone());
            }
        }
        ExprKind::Binary { op, left, right } => {
            if matches!(op, BinOp::Eq | BinOp::NotEq) {
                if let Some(ty) = types.expr_types.get(&left.span) {
                    let concrete = ty.substitute(subst);
                    let tn = type_owner_name(&concrete);
                    out.insert(format!("{}__eq", tn));
                }
            }
            collect_fn_refs_in_expr(left, types, info, owner, subst, out);
            collect_fn_refs_in_expr(right, types, info, owner, subst, out);
        }
        ExprKind::Call { callee, args } => {
            collect_fn_refs_in_expr(callee, types, info, owner, subst, out);
            for a in args {
                collect_fn_refs_in_expr(a, types, info, owner, subst, out);
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            if let Some(rty) = types.expr_types.get(&receiver.span) {
                let concrete = rty.substitute(subst);
                let tn = type_owner_name(&concrete);
                out.insert(format!("{}__{}", tn, method));
            }
            if let Some(o) = owner {
                if matches!(&receiver.kind, ExprKind::Ident(id) if id == "self") {
                    out.insert(format!("{}__{}", o, method));
                }
            }
            collect_fn_refs_in_expr(receiver, types, info, owner, subst, out);
            for a in args {
                collect_fn_refs_in_expr(a, types, info, owner, subst, out);
            }
        }
        ExprKind::MacroCall { name, args, .. } => {
            if matches!(name.as_str(), "println" | "print" | "eprintln" | "format" | "dbg" | "panic") {
                for a in args {
                    if let Some(ty) = types.expr_types.get(&a.span) {
                        let concrete = ty.substitute(subst);
                        let tn = type_owner_name(&concrete);
                        out.insert(format!("{}__debug_str", tn));
                    }
                }
            }
            for a in args {
                collect_fn_refs_in_expr(a, types, info, owner, subst, out);
            }
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::Ref { expr: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::Try(e)
        | ExprKind::Await(e)
        | ExprKind::Field { expr: e, .. }
        | ExprKind::TupleIndex { expr: e, .. } => {
            collect_fn_refs_in_expr(e, types, info, owner, subst, out);
        }
        ExprKind::Assign { target: a, value: b, .. }
        | ExprKind::Index { expr: a, index: b }
        | ExprKind::ArrayRepeat { value: a, count: b } => {
            collect_fn_refs_in_expr(a, types, info, owner, subst, out);
            collect_fn_refs_in_expr(b, types, info, owner, subst, out);
        }
        ExprKind::Tuple(es) | ExprKind::Array(es) => {
            for e in es {
                collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            }
        }
        ExprKind::StructLit { fields, rest, .. } => {
            for (_, e) in fields {
                collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            }
            if let Some(r) = rest {
                collect_fn_refs_in_expr(r, types, info, owner, subst, out);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                collect_fn_refs_in_expr(s, types, info, owner, subst, out);
            }
            if let Some(e) = end {
                collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b, .. } => {
            collect_fn_refs_in_block(b, types, info, owner, subst, out);
        }
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_fn_refs_in_expr(cond, types, info, owner, subst, out);
            collect_fn_refs_in_block(then_branch, types, info, owner, subst, out);
            if let Some(eb) = else_branch {
                collect_fn_refs_in_expr(eb, types, info, owner, subst, out);
            }
        }
        ExprKind::IfLet {
            expr: e,
            then_branch,
            else_branch,
            ..
        } => {
            collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            collect_fn_refs_in_block(then_branch, types, info, owner, subst, out);
            if let Some(eb) = else_branch {
                collect_fn_refs_in_expr(eb, types, info, owner, subst, out);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_fn_refs_in_expr(scrutinee, types, info, owner, subst, out);
            for a in arms {
                if let Some(g) = &a.guard {
                    collect_fn_refs_in_expr(g, types, info, owner, subst, out);
                }
                collect_fn_refs_in_expr(&a.body, types, info, owner, subst, out);
            }
        }
        ExprKind::While { cond, body, .. } => {
            collect_fn_refs_in_expr(cond, types, info, owner, subst, out);
            collect_fn_refs_in_block(body, types, info, owner, subst, out);
        }
        ExprKind::WhileLet { expr: e, body, .. } | ExprKind::For { iter: e, body, .. } => {
            collect_fn_refs_in_expr(e, types, info, owner, subst, out);
            collect_fn_refs_in_block(body, types, info, owner, subst, out);
        }
        ExprKind::Break { value: Some(v), .. } | ExprKind::Return(Some(v)) => {
            collect_fn_refs_in_expr(v, types, info, owner, subst, out);
        }
        ExprKind::Closure { body, .. } => {
            collect_fn_refs_in_expr(body, types, info, owner, subst, out);
        }
        _ => {}
    }
}

// ==================== LOOP BUFFERVEC HOISTING ====================

fn analyze_loop_hoists_in_block(block: &Block, types: &TypeTable, info: &mut OptimizationInfo) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { init: Some(e), .. } => analyze_loop_hoists_in_expr(e, types, info),
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => analyze_loop_hoists_in_expr(e, types, info),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        analyze_loop_hoists_in_expr(tail, types, info);
    }
}

fn analyze_loop_hoists_in_expr(expr: &Expr, types: &TypeTable, info: &mut OptimizationInfo) {
    match &expr.kind {
        ExprKind::For { pat, iter, body, .. } => {
            // Check inner loops first
            analyze_loop_hoists_in_block(body, types, info);

            // Check if this is `for idx in start..end` with repeated `bv[idx].field` accesses
            if matches!(iter.kind, ExprKind::Range { .. }) {
                if let PatternKind::Ident { name: idx_var, .. } = &pat.kind {
                    let mut counts: HashMap<String, (usize, usize)> = HashMap::new(); // bv_name -> (uses, stride)
                    let mut invalidated: HashSet<String> = HashSet::new();
                    scan_bufvec_accesses_in_block(body, idx_var, types, &mut counts, &mut invalidated);

                    let mut hoists = Vec::new();
                    let mut first_stride = None;
                    let mut sorted_bvs: Vec<(String, (usize, usize))> = counts.into_iter().collect();
                    sorted_bvs.sort_by(|a, b| a.0.cmp(&b.0));

                    for (bv_name, (uses, stride)) in sorted_bvs {
                        if uses >= 2 && !invalidated.contains(&bv_name) && !invalidated.contains(idx_var) {
                            hoists.push(LoopBufferHoist {
                                buf_local: format!("_{}_buf", bv_name),
                                off_local: if *first_stride.get_or_insert(stride) == stride {
                                    format!("_{}_off", idx_var)
                                } else {
                                    format!("_{}_off_{}", idx_var, stride)
                                },
                                bv_name,
                                index_var: idx_var.clone(),
                                stride,
                            });
                        }
                    }
                    if !hoists.is_empty() {
                        info.stats.loops_hoisted += hoists.len();
                        info.loop_hoists.insert(expr.span, hoists);
                    }
                }
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b, .. } => {
            analyze_loop_hoists_in_block(b, types, info);
        }
        ExprKind::While { body, .. } | ExprKind::WhileLet { body, .. } => {
            analyze_loop_hoists_in_block(body, types, info);
        }
        ExprKind::If {
            then_branch,
            else_branch,
            ..
        }
        | ExprKind::IfLet {
            then_branch,
            else_branch,
            ..
        } => {
            analyze_loop_hoists_in_block(then_branch, types, info);
            if let Some(eb) = else_branch {
                analyze_loop_hoists_in_expr(eb, types, info);
            }
        }
        ExprKind::Match { arms, .. } => {
            for a in arms {
                analyze_loop_hoists_in_expr(&a.body, types, info);
            }
        }
        _ => {}
    }
}

fn scan_bufvec_accesses_in_block(
    block: &Block,
    idx_var: &str,
    types: &TypeTable,
    counts: &mut HashMap<String, (usize, usize)>,
    invalidated: &mut HashSet<String>,
) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { pat, init, .. } => {
                if let PatternKind::Ident { name, .. } = &pat.kind {
                    invalidated.insert(name.clone());
                }
                if let Some(e) = init {
                    scan_bufvec_accesses_in_expr(e, idx_var, types, counts, invalidated);
                }
            }
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => {
                scan_bufvec_accesses_in_expr(e, idx_var, types, counts, invalidated);
            }
            _ => {}
        }
    }
    if let Some(t) = &block.tail {
        scan_bufvec_accesses_in_expr(t, idx_var, types, counts, invalidated);
    }
}

fn scan_bufvec_accesses_in_expr(
    expr: &Expr,
    idx_var: &str,
    types: &TypeTable,
    counts: &mut HashMap<String, (usize, usize)>,
    invalidated: &mut HashSet<String>,
) {
    match &expr.kind {
        ExprKind::Field { expr: obj, .. } => {
            if let ExprKind::Index { expr: bv, index } = &obj.kind {
                if let (ExprKind::Ident(bv_name), ExprKind::Ident(i_name)) =
                    (&bv.kind, &index.kind)
                {
                    if i_name == idx_var {
                        if let Some(Type::BufferVec(elem)) =
                            types.expr_types.get(&bv.span).map(|t| t.deref_all())
                        {
                            if let Type::Struct(sname, _) = elem.as_ref() {
                                if let Some(layout) = types.packed_layouts.get(sname) {
                                    let entry = counts
                                        .entry(bv_name.clone())
                                        .or_insert((0, layout.stride));
                                    entry.0 += 1;
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            scan_bufvec_accesses_in_expr(obj, idx_var, types, counts, invalidated);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => {
            if matches!(method.as_str(), "push" | "pop" | "clear") {
                if let ExprKind::Ident(bv_name) = &receiver.kind {
                    invalidated.insert(bv_name.clone());
                }
            }
            scan_bufvec_accesses_in_expr(receiver, idx_var, types, counts, invalidated);
            for a in args {
                scan_bufvec_accesses_in_expr(a, idx_var, types, counts, invalidated);
            }
        }
        ExprKind::Assign { target, value, .. } => {
            if let ExprKind::Ident(name) = &target.kind {
                invalidated.insert(name.clone());
            }
            scan_bufvec_accesses_in_expr(target, idx_var, types, counts, invalidated);
            scan_bufvec_accesses_in_expr(value, idx_var, types, counts, invalidated);
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::Index { expr: left, index: right } => {
            scan_bufvec_accesses_in_expr(left, idx_var, types, counts, invalidated);
            scan_bufvec_accesses_in_expr(right, idx_var, types, counts, invalidated);
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::Ref { expr: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::Try(e)
        | ExprKind::Await(e) => {
            scan_bufvec_accesses_in_expr(e, idx_var, types, counts, invalidated);
        }
        ExprKind::Call { callee, args } => {
            scan_bufvec_accesses_in_expr(callee, idx_var, types, counts, invalidated);
            for a in args {
                if matches!(a.kind, ExprKind::Ref { is_mut: true, .. })
                    || matches!(types.expr_types.get(&a.span).map(Type::deref_all), Some(Type::BufferVec(_)))
                {
                    crate::borrowcheck::collect_idents_in_expr(a, invalidated);
                }
                scan_bufvec_accesses_in_expr(a, idx_var, types, counts, invalidated);
            }
        }
        ExprKind::Block(b) => scan_bufvec_accesses_in_block(b, idx_var, types, counts, invalidated),
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            scan_bufvec_accesses_in_expr(cond, idx_var, types, counts, invalidated);
            scan_bufvec_accesses_in_block(then_branch, idx_var, types, counts, invalidated);
            if let Some(eb) = else_branch {
                scan_bufvec_accesses_in_expr(eb, idx_var, types, counts, invalidated);
            }
        }
        ExprKind::MacroCall { args, .. } | ExprKind::Tuple(args) | ExprKind::Array(args) => {
            for a in args {
                scan_bufvec_accesses_in_expr(a, idx_var, types, counts, invalidated);
            }
        }
        ExprKind::Ident(_) => {}
        _ => crate::borrowcheck::collect_idents_in_expr(expr, invalidated),
    }
}

// ==================== GENERIC SUBSTITUTION ====================

fn subst_type_expr(ty: &mut TypeExpr, subst: &HashMap<String, Type>) {
    match ty {
        TypeExpr::Path {
            segments,
            args,
            span,
        } => {
            if segments.len() == 1 && args.is_empty() {
                if let Some(concrete) = subst.get(&segments[0]) {
                    *ty = type_to_type_expr(concrete, *span);
                    return;
                }
            }
            for a in args {
                subst_type_expr(a, subst);
            }
        }
        TypeExpr::Ref { inner, .. } => subst_type_expr(inner, subst),
        TypeExpr::Tuple(ts, _) => {
            for t in ts {
                subst_type_expr(t, subst);
            }
        }
        TypeExpr::Array { elem, .. } => subst_type_expr(elem, subst),
        TypeExpr::Fn { params, ret, .. } => {
            for p in params {
                subst_type_expr(p, subst);
            }
            subst_type_expr(ret, subst);
        }
        _ => {}
    }
}

fn type_to_type_expr(t: &Type, span: Span) -> TypeExpr {
    match t {
        Type::Ref { is_mut, inner } => TypeExpr::Ref {
            is_mut: *is_mut,
            inner: Box::new(type_to_type_expr(inner, span)),
            span,
        },
        Type::Unit => TypeExpr::Unit(span),
        other => TypeExpr::Path {
            segments: vec![type_owner_name(other)],
            args: Vec::new(),
            span,
        },
    }
}

// ==================== CONSTANT FOLDING & ALGEBRAIC SIMPLIFICATION ====================

fn fold_block(
    block: &mut Block,
    const_ints: &HashMap<String, i64>,
    const_floats: &HashMap<String, f64>,
    propagate_consts: Option<&HashSet<Span>>,
    folded: &mut usize,
) {
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let { init: Some(e), .. } => {
                fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            }
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => {
                fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            }
            _ => {}
        }
    }
    if let Some(tail) = &mut block.tail {
        fold_expr(tail, const_ints, const_floats, propagate_consts, folded);
    }
}

fn fold_expr(
    expr: &mut Expr,
    const_ints: &HashMap<String, i64>,
    const_floats: &HashMap<String, f64>,
    propagate_consts: Option<&HashSet<Span>>,
    folded: &mut usize,
) {
    // Propagate scalar constants directly when `-O2`
    if propagate_consts.is_some_and(|refs| refs.contains(&expr.span)) {
        if let ExprKind::Ident(name) = &expr.kind {
            if let Some(&v) = const_ints.get(name) {
                expr.kind = ExprKind::Int(v, None);
                *folded += 1;
                return;
            }
            if let Some(&v) = const_floats.get(name) {
                expr.kind = ExprKind::Float(v, None);
                *folded += 1;
                return;
            }
        }
    }

    match &mut expr.kind {
        ExprKind::Unary { op, expr: inner } => {
            fold_expr(inner, const_ints, const_floats, propagate_consts, folded);
            match (&*op, &inner.kind) {
                (UnaryOp::Neg, ExprKind::Int(v, s)) => {
                    if let Some(n) = v.checked_neg() {
                        expr.kind = ExprKind::Int(n, s.clone());
                        *folded += 1;
                    }
                }
                (UnaryOp::Neg, ExprKind::Float(v, s)) => {
                    expr.kind = ExprKind::Float(-v, s.clone());
                    *folded += 1;
                }
                (UnaryOp::Not, ExprKind::Bool(b)) => {
                    expr.kind = ExprKind::Bool(!b);
                    *folded += 1;
                }
                _ => {}
            }
        }
        ExprKind::Binary { op, left, right } => {
            fold_expr(left, const_ints, const_floats, propagate_consts, folded);
            fold_expr(right, const_ints, const_floats, propagate_consts, folded);

            // Constant-constant folding
            match (&left.kind, &right.kind) {
                (ExprKind::Int(a, sa), ExprKind::Int(b, sb))
                    if a.unsigned_abs() < (1 << 53) && b.unsigned_abs() < (1 << 53) =>
                {
                    let suf = sa.clone().or_else(|| sb.clone());
                    let res = match op {
                        BinOp::Add => a.checked_add(*b).map(|v| ExprKind::Int(v, suf)),
                        BinOp::Sub => a.checked_sub(*b).map(|v| ExprKind::Int(v, suf)),
                        BinOp::Mul => a.checked_mul(*b).map(|v| ExprKind::Int(v, suf)),
                        BinOp::Div => a.checked_div(*b).map(|v| ExprKind::Int(v, suf)),
                        BinOp::Rem => a.checked_rem(*b).map(|v| ExprKind::Int(v, suf)),
                        BinOp::BitAnd => Some(ExprKind::Int((*a & *b) as u32 as i64, suf)),
                        BinOp::BitOr => Some(ExprKind::Int((*a | *b) as u32 as i64, suf)),
                        BinOp::BitXor => Some(ExprKind::Int((*a ^ *b) as u32 as i64, suf)),
                        BinOp::Shl if (0..32).contains(b) => {
                            Some(ExprKind::Int(((*a as u32) << *b) as i64, suf))
                        }
                        BinOp::Shr if (0..32).contains(b) && (0..=i32::MAX as i64).contains(a) => {
                            Some(ExprKind::Int(a >> b, suf))
                        }
                        BinOp::Eq => Some(ExprKind::Bool(a == b)),
                        BinOp::NotEq => Some(ExprKind::Bool(a != b)),
                        BinOp::Lt => Some(ExprKind::Bool(a < b)),
                        BinOp::LtEq => Some(ExprKind::Bool(a <= b)),
                        BinOp::Gt => Some(ExprKind::Bool(a > b)),
                        BinOp::GtEq => Some(ExprKind::Bool(a >= b)),
                        _ => None,
                    };
                    if let Some(new_kind) = res {
                        expr.kind = new_kind;
                        *folded += 1;
                        return;
                    }
                }
                (ExprKind::Float(a, sa), ExprKind::Float(b, sb)) => {
                    let suf = sa.clone().or_else(|| sb.clone());
                    let res = match op {
                        BinOp::Add => Some(ExprKind::Float(a + b, suf)),
                        BinOp::Sub => Some(ExprKind::Float(a - b, suf)),
                        BinOp::Mul => Some(ExprKind::Float(a * b, suf)),
                        BinOp::Div if *b != 0.0 => Some(ExprKind::Float(a / b, suf)),
                        _ => None,
                    };
                    if let Some(new_kind) = res {
                        if matches!(new_kind, ExprKind::Float(v, _) if !v.is_finite()) {
                            return;
                        }
                        expr.kind = new_kind;
                        *folded += 1;
                        return;
                    }
                }
                (ExprKind::Bool(a), ExprKind::Bool(b)) => {
                    let res = match op {
                        BinOp::And => Some(ExprKind::Bool(*a && *b)),
                        BinOp::Or => Some(ExprKind::Bool(*a || *b)),
                        BinOp::Eq => Some(ExprKind::Bool(a == b)),
                        BinOp::NotEq => Some(ExprKind::Bool(a != b)),
                        _ => None,
                    };
                    if let Some(new_kind) = res {
                        expr.kind = new_kind;
                        *folded += 1;
                        return;
                    }
                }
                _ => {}
            }

            // Algebraic identity simplifications (x + 0 -> x, x * 1 -> x, true && x -> x)
            let simplified = match (&*op, &left.kind, &right.kind) {
                (BinOp::Add, _, ExprKind::Int(0, _)) | (BinOp::Sub, _, ExprKind::Int(0, _)) => {
                    Some(left.kind.clone())
                }
                (BinOp::Add, ExprKind::Int(0, _), _) => Some(right.kind.clone()),
                (BinOp::Mul, _, ExprKind::Int(1, _)) | (BinOp::Div, _, ExprKind::Int(1, _)) => {
                    Some(left.kind.clone())
                }
                (BinOp::Mul, ExprKind::Int(1, _), _) => Some(right.kind.clone()),
                (BinOp::And, ExprKind::Bool(true), _) | (BinOp::Or, ExprKind::Bool(false), _) => {
                    Some(right.kind.clone())
                }
                _ => None,
            };
            if let Some(k) = simplified {
                expr.kind = k;
                *folded += 1;
            }
        }
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            fold_expr(cond, const_ints, const_floats, propagate_consts, folded);
            fold_block(then_branch, const_ints, const_floats, propagate_consts, folded);
            if let Some(eb) = else_branch {
                fold_expr(eb, const_ints, const_floats, propagate_consts, folded);
            }
            // Constant branch elimination: `if true { a } else { b }` -> `{ a }`
            if let ExprKind::Bool(b) = cond.kind {
                if b {
                    expr.kind = ExprKind::Block(then_branch.clone());
                    *folded += 1;
                } else if let Some(eb) = else_branch {
                    expr.kind = eb.kind.clone();
                    *folded += 1;
                }
            }
        }
        ExprKind::Assign { target, value, .. } => {
            fold_expr(target, const_ints, const_floats, propagate_consts, folded);
            fold_expr(value, const_ints, const_floats, propagate_consts, folded);
        }
        ExprKind::Cast { expr: e, .. }
        | ExprKind::Ref { expr: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::Try(e)
        | ExprKind::Await(e)
        | ExprKind::Field { expr: e, .. }
        | ExprKind::TupleIndex { expr: e, .. } => {
            fold_expr(e, const_ints, const_floats, propagate_consts, folded)
        }
        ExprKind::Index { expr: e, index } => {
            fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            fold_expr(index, const_ints, const_floats, propagate_consts, folded);
        }
        ExprKind::Call { callee, args } => {
            fold_expr(callee, const_ints, const_floats, propagate_consts, folded);
            for a in args {
                fold_expr(a, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            fold_expr(receiver, const_ints, const_floats, propagate_consts, folded);
            for a in args {
                fold_expr(a, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::Tuple(es) | ExprKind::Array(es) | ExprKind::MacroCall { args: es, .. } => {
            for e in es {
                fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::ArrayRepeat { value, count } => {
            fold_expr(value, const_ints, const_floats, propagate_consts, folded);
            fold_expr(count, const_ints, const_floats, propagate_consts, folded);
        }
        ExprKind::StructLit { fields, rest, .. } => {
            for (_, e) in fields {
                fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            }
            if let Some(r) = rest {
                fold_expr(r, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(s) = start {
                fold_expr(s, const_ints, const_floats, propagate_consts, folded);
            }
            if let Some(e) = end {
                fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b, .. } => {
            fold_block(b, const_ints, const_floats, propagate_consts, folded)
        }
        ExprKind::IfLet {
            expr: e,
            then_branch,
            else_branch,
            ..
        } => {
            fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            fold_block(then_branch, const_ints, const_floats, propagate_consts, folded);
            if let Some(eb) = else_branch {
                fold_expr(eb, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            fold_expr(scrutinee, const_ints, const_floats, propagate_consts, folded);
            for a in arms {
                if let Some(g) = &mut a.guard {
                    fold_expr(g, const_ints, const_floats, propagate_consts, folded);
                }
                fold_expr(&mut a.body, const_ints, const_floats, propagate_consts, folded);
            }
        }
        ExprKind::While { cond, body, .. } => {
            fold_expr(cond, const_ints, const_floats, propagate_consts, folded);
            fold_block(body, const_ints, const_floats, propagate_consts, folded);
        }
        ExprKind::WhileLet { expr: e, body, .. } | ExprKind::For { iter: e, body, .. } => {
            fold_expr(e, const_ints, const_floats, propagate_consts, folded);
            fold_block(body, const_ints, const_floats, propagate_consts, folded);
        }
        ExprKind::Break { value: Some(v), .. } | ExprKind::Return(Some(v)) => {
            fold_expr(v, const_ints, const_floats, propagate_consts, folded);
        }
        ExprKind::Closure { body, .. } => {
            fold_expr(body, const_ints, const_floats, propagate_consts, folded)
        }
        _ => {}
    }
}

// ==================== ZERO-COST ITERATOR FUSION ====================

fn detect_fused_iters_in_block(block: &Block, types: &TypeTable, info: &mut OptimizationInfo) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { init: Some(e), .. } => detect_fused_iters_in_expr(e, types, info),
            Stmt::Expr(e) | Stmt::ExprNoSemi(e) => detect_fused_iters_in_expr(e, types, info),
            _ => {}
        }
    }
    if let Some(tail) = &block.tail {
        detect_fused_iters_in_expr(tail, types, info);
    }
}

fn detect_fused_iters_in_expr(expr: &Expr, types: &TypeTable, info: &mut OptimizationInfo) {
    if let Some(plan) = try_extract_iter_plan(expr, types) {
        info.fused_iters.insert(expr.span, plan);
        info.stats.iterators_fused += 1;
        if !matches!(expr.kind, ExprKind::For { .. }) {
            return;
        }
    }

    match &expr.kind {
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::Ref { expr: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::Try(e)
        | ExprKind::Await(e)
        | ExprKind::Field { expr: e, .. }
        | ExprKind::TupleIndex { expr: e, .. } => detect_fused_iters_in_expr(e, types, info),
        ExprKind::Binary { left, right, .. }
        | ExprKind::Assign {
            target: left,
            value: right,
            ..
        }
        | ExprKind::Index {
            expr: left,
            index: right,
        }
        | ExprKind::ArrayRepeat {
            value: left,
            count: right,
        } => {
            detect_fused_iters_in_expr(left, types, info);
            detect_fused_iters_in_expr(right, types, info);
        }
        ExprKind::Call { callee, args } => {
            detect_fused_iters_in_expr(callee, types, info);
            for a in args {
                detect_fused_iters_in_expr(a, types, info);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            detect_fused_iters_in_expr(receiver, types, info);
            for a in args {
                detect_fused_iters_in_expr(a, types, info);
            }
        }
        ExprKind::Tuple(es) | ExprKind::Array(es) | ExprKind::MacroCall { args: es, .. } => {
            for e in es {
                detect_fused_iters_in_expr(e, types, info);
            }
        }
        ExprKind::StructLit { fields, rest, .. } => {
            for (_, e) in fields {
                detect_fused_iters_in_expr(e, types, info);
            }
            if let Some(r) = rest {
                detect_fused_iters_in_expr(r, types, info);
            }
        }
        ExprKind::Block(b) | ExprKind::Loop { body: b, .. } => {
            detect_fused_iters_in_block(b, types, info);
        }
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            detect_fused_iters_in_expr(cond, types, info);
            detect_fused_iters_in_block(then_branch, types, info);
            if let Some(eb) = else_branch {
                detect_fused_iters_in_expr(eb, types, info);
            }
        }
        ExprKind::IfLet {
            expr: e,
            then_branch,
            else_branch,
            ..
        } => {
            detect_fused_iters_in_expr(e, types, info);
            detect_fused_iters_in_block(then_branch, types, info);
            if let Some(eb) = else_branch {
                detect_fused_iters_in_expr(eb, types, info);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            detect_fused_iters_in_expr(scrutinee, types, info);
            for a in arms {
                detect_fused_iters_in_expr(&a.body, types, info);
            }
        }
        ExprKind::While { cond, body, .. } => {
            detect_fused_iters_in_expr(cond, types, info);
            detect_fused_iters_in_block(body, types, info);
        }
        ExprKind::WhileLet { expr: e, body, .. } | ExprKind::For { iter: e, body, .. } => {
            detect_fused_iters_in_expr(e, types, info);
            detect_fused_iters_in_block(body, types, info);
        }
        ExprKind::Break { value: Some(v), .. } | ExprKind::Return(Some(v)) => {
            detect_fused_iters_in_expr(v, types, info);
        }
        ExprKind::Closure { body, .. } => detect_fused_iters_in_expr(body, types, info),
        _ => {}
    }
}

fn try_extract_iter_plan(expr: &Expr, types: &TypeTable) -> Option<FusedIterPlan> {
    if let ExprKind::For { label, pat, iter, body } = &expr.kind {
        if !matches!(types.expr_types.get(&iter.span)?, Type::Iterator(_)) {
            return None;
        }
        let mut stages = Vec::new();
        let source = unwind_iter_chain(iter, types, &mut stages)?;
        if stages.is_empty() {
            return None;
        }
        stages.reverse();
        return Some(FusedIterPlan {
            source,
            stages,
            consumer: IterConsumer::For {
                label: label.clone(),
                pat: pat.clone(),
                body: body.clone(),
            },
        });
    }
    let ExprKind::MethodCall {
        receiver,
        method,
        args,
        ..
    } = &expr.kind
    else {
        return None;
    };

    let rty = types.expr_types.get(&receiver.span)?;
    if !matches!(rty.deref_all(), Type::Iterator(_) | Type::Range(_)) {
        return None;
    }

    let consumer = match method.as_str() {
        "sum" => IterConsumer::Sum,
        "product" => IterConsumer::Product,
        "count" => IterConsumer::Count,
        "collect" => IterConsumer::Collect,
        "min" => IterConsumer::Min,
        "max" => IterConsumer::Max,
        "fold" => {
            let init = args.first()?.clone();
            if let ExprKind::Closure { params, body, .. } = &args.get(1)?.kind {
                let acc_param = params.first()?.0.clone();
                let item_param = params.get(1)?.0.clone();
                IterConsumer::Fold {
                    init,
                    acc_param,
                    item_param,
                    body: (**body).clone(),
                }
            } else {
                return None;
            }
        }
        "any" => {
            let (p, b) = extract_1arg_closure(args.first()?)?;
            IterConsumer::Any { param: p, pred: b }
        }
        "all" => {
            let (p, b) = extract_1arg_closure(args.first()?)?;
            IterConsumer::All { param: p, pred: b }
        }
        "find" => {
            let (p, b) = extract_1arg_closure(args.first()?)?;
            IterConsumer::Find { param: p, pred: b }
        }
        "for_each" => {
            let (p, b) = extract_1arg_closure(args.first()?)?;
            IterConsumer::ForEach { param: p, body: b }
        }
        _ => return None,
    };

    let mut stages = Vec::new();
    let source = unwind_iter_chain(receiver, types, &mut stages)?;
    stages.reverse();

    Some(FusedIterPlan {
        source,
        stages,
        consumer,
    })
}

fn unwind_iter_chain(
    expr: &Expr,
    types: &TypeTable,
    stages_rev: &mut Vec<IterStage>,
) -> Option<IterSource> {
    match &expr.kind {
        ExprKind::Range {
            start: Some(s),
            end: Some(e),
            inclusive,
        } => Some(IterSource::Range {
            start: (**s).clone(),
            end: (**e).clone(),
            inclusive: *inclusive,
            step: 1,
        }),
        ExprKind::MethodCall {
            receiver,
            method,
            args,
            ..
        } => match method.as_str() {
            "iter" | "into_iter" => {
                let rty = types
                    .expr_types
                    .get(&receiver.span)
                    .cloned()
                    .unwrap_or(Type::Unknown);
                match rty.deref_all() {
                    Type::Range(_) => unwind_iter_chain(receiver, types, stages_rev),
                    Type::BufferVec(e) => Some(IterSource::Slice {
                        expr: (**receiver).clone(),
                        is_buffer_vec: true,
                        elem_ty: e.as_ref().clone(),
                    }),
                    Type::Vec(e) | Type::Array(e, _) => Some(IterSource::Slice {
                        expr: (**receiver).clone(),
                        is_buffer_vec: false,
                        elem_ty: e.as_ref().clone(),
                    }),
                    _ => Some(IterSource::Slice {
                        expr: (**receiver).clone(),
                        is_buffer_vec: false,
                        elem_ty: Type::Unknown,
                    }),
                }
            }
            "filter" => {
                let (p, b) = extract_1arg_closure(args.first()?)?;
                stages_rev.push(IterStage::Filter { param: p, pred: b });
                unwind_iter_chain(receiver, types, stages_rev)
            }
            "map" => {
                let (p, b) = extract_1arg_closure(args.first()?)?;
                stages_rev.push(IterStage::Map { param: p, body: b });
                unwind_iter_chain(receiver, types, stages_rev)
            }
            "enumerate" => {
                stages_rev.push(IterStage::Enumerate);
                unwind_iter_chain(receiver, types, stages_rev)
            }
            "take" => {
                stages_rev.push(IterStage::Take(args.first()?.clone()));
                unwind_iter_chain(receiver, types, stages_rev)
            }
            "step_by" => {
                stages_rev.push(IterStage::StepBy(args.first()?.clone()));
                unwind_iter_chain(receiver, types, stages_rev)
            }
            "skip" => {
                stages_rev.push(IterStage::Skip(args.first()?.clone()));
                unwind_iter_chain(receiver, types, stages_rev)
            }
            _ => None,
        },
        _ => None,
    }
}

fn extract_1arg_closure(expr: &Expr) -> Option<(String, Expr)> {
    if let ExprKind::Closure { params, body, .. } = &expr.kind {
        let p = params.first()?.0.clone();
        Some((p, (**body).clone()))
    } else {
        None
    }
}
