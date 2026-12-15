use crate::span::Span;

#[derive(Debug, Clone)]
pub struct Program {
    pub inner_attrs: Vec<Attribute>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<AttrArg>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum AttrArg {
    Ident(String),
    NameValue(String, String),
}

#[derive(Debug, Clone)]
pub struct GenericParam {
    pub name: String,
    pub bounds: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Item {
    Fn(FnDecl),
    Struct(StructDecl),
    Enum(EnumDecl),
    Trait(TraitDecl),
    Impl(ImplBlock),
    Const(ConstDecl),
    TypeAlias(TypeAliasDecl),
    ExternBlock(ExternBlock),
    Mod(ModDecl),
    Use(UseDecl),
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub attrs: Vec<Attribute>,
    pub is_pub: bool,
    pub is_async: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret_ty: Option<TypeExpr>,
    pub body: Option<Block>, // None for trait signatures or extern fns
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub is_mut: bool,
    pub name: String,
    pub ty: TypeExpr,
    pub is_self: bool,
    pub self_kind: Option<SelfKind>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfKind {
    Value,
    Ref,
    RefMut,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub attrs: Vec<Attribute>,
    pub is_pub: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub kind: StructKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum StructKind {
    Named(Vec<FieldDecl>),
    Tuple(Vec<TypeExpr>),
    Unit,
}

#[derive(Debug, Clone)]
pub struct FieldDecl {
    pub is_pub: bool,
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumDecl {
    pub attrs: Vec<Attribute>,
    pub is_pub: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub variants: Vec<EnumVariant>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: String,
    pub kind: VariantKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum VariantKind {
    Unit,
    Tuple(Vec<TypeExpr>),
    Struct(Vec<FieldDecl>),
}

#[derive(Debug, Clone)]
pub struct TraitDecl {
    pub attrs: Vec<Attribute>,
    pub is_pub: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ImplBlock {
    pub attrs: Vec<Attribute>,
    pub generics: Vec<GenericParam>,
    pub trait_name: Option<String>,
    pub target_ty: TypeExpr,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ConstDecl {
    pub is_pub: bool,
    pub name: String,
    pub ty: TypeExpr,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypeAliasDecl {
    pub is_pub: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub target: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ExternBlock {
    pub abi: String, // e.g. "luau"
    pub items: Vec<ExternItem>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum ExternItem {
    Type {
        attrs: Vec<Attribute>,
        is_pub: bool,
        name: String,
        methods: Vec<ExternFn>,
        span: Span,
    },
    Fn(ExternFn),
    Static {
        attrs: Vec<Attribute>,
        is_pub: bool,
        name: String,
        ty: TypeExpr,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub struct ExternFn {
    pub attrs: Vec<Attribute>,
    pub is_pub: bool,
    pub name: String,
    pub params: Vec<Param>,
    pub ret_ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct ModDecl {
    pub is_pub: bool,
    pub name: String,
    pub items: Option<Vec<Item>>, // None for external `mod foo;`
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct UseDecl {
    pub is_pub: bool,
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub glob: bool,
    pub group: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypeExpr {
    Path {
        segments: Vec<String>,
        args: Vec<TypeExpr>,
        span: Span,
    },
    Ref {
        is_mut: bool,
        inner: Box<TypeExpr>,
        span: Span,
    },
    Tuple(Vec<TypeExpr>, Span),
    Array {
        elem: Box<TypeExpr>,
        len: usize,
        span: Span,
    },
    Fn {
        params: Vec<TypeExpr>,
        ret: Box<TypeExpr>,
        span: Span,
    },
    Unit(Span),
    SelfType(Span),
    Infer(Span),
}

impl TypeExpr {
    pub fn span(&self) -> Span {
        match self {
            TypeExpr::Path { span, .. }
            | TypeExpr::Ref { span, .. }
            | TypeExpr::Tuple(_, span)
            | TypeExpr::Array { span, .. }
            | TypeExpr::Fn { span, .. }
            | TypeExpr::Unit(span)
            | TypeExpr::SelfType(span)
            | TypeExpr::Infer(span) => *span,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let {
        pat: Pattern,
        ty: Option<TypeExpr>,
        init: Option<Expr>,
        span: Span,
    },
    Expr(Expr),
    ExprNoSemi(Expr),
    Item(Box<Item>),
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Int(i64, Option<String>),
    Float(f64, Option<String>),
    Bool(bool),
    Str(String),
    Char(char),
    Unit,

    Ident(String),
    Path(Vec<String>, Vec<TypeExpr>), // e.g., Enum::Variant or Vec::<i32>::new

    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        ty: TypeExpr,
    },
    Ref {
        is_mut: bool,
        expr: Box<Expr>,
    },
    Deref(Box<Expr>),
    Try(Box<Expr>), // expr?
    Await(Box<Expr>), // expr.await

    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        turbofish: Vec<TypeExpr>,
        args: Vec<Expr>,
    },
    Field {
        expr: Box<Expr>,
        field: String,
    },
    TupleIndex {
        expr: Box<Expr>,
        index: usize,
    },
    Index {
        expr: Box<Expr>,
        index: Box<Expr>,
    },

    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    ArrayRepeat {
        value: Box<Expr>,
        count: Box<Expr>,
    },
    StructLit {
        path: Vec<String>,
        fields: Vec<(String, Expr)>,
        rest: Option<Box<Expr>>,
    },
    Range {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },

    Block(Block),
    If {
        cond: Box<Expr>,
        then_branch: Block,
        else_branch: Option<Box<Expr>>,
    },
    IfLet {
        pat: Pattern,
        expr: Box<Expr>,
        then_branch: Block,
        else_branch: Option<Box<Expr>>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Loop {
        label: Option<String>,
        body: Block,
    },
    While {
        label: Option<String>,
        cond: Box<Expr>,
        body: Block,
    },
    WhileLet {
        label: Option<String>,
        pat: Pattern,
        expr: Box<Expr>,
        body: Block,
    },
    For {
        label: Option<String>,
        pat: Pattern,
        iter: Box<Expr>,
        body: Block,
    },

    Break {
        label: Option<String>,
        value: Option<Box<Expr>>,
    },
    Continue {
        label: Option<String>,
    },
    Return(Option<Box<Expr>>),

    Closure {
        params: Vec<(String, Option<TypeExpr>)>,
        ret_ty: Option<TypeExpr>,
        body: Box<Expr>,
    },

    MacroCall {
        name: String,
        args: Vec<Expr>,
        /// Special support for `matches!(expr, pat)`
        match_pat: Option<Pattern>,
    },
}

#[derive(Debug, Clone)]
pub struct MatchArm {
    pub pat: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum PatternKind {
    Wildcard,
    Ident {
        is_mut: bool,
        name: String,
    },
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Range {
        start: i64,
        end: i64,
        inclusive: bool,
    },
    Tuple(Vec<Pattern>),
    TupleStruct {
        path: Vec<String>,
        elems: Vec<Pattern>,
    },
    Struct {
        path: Vec<String>,
        fields: Vec<(String, Pattern)>,
        has_rest: bool,
    },
    Path(Vec<String>), // Unit enum variant like Color::Red or None
    Or(Vec<Pattern>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    And,
    Or,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
}

/// Assigns fresh unique synthetic spans to every AST node inside an `ImplBlock` or `FnDecl`
/// so synthesized `#[derive(...)]` methods and cloned default trait methods never collide
/// in `TypeTable::expr_types`.
pub struct SpanRefresher {
    next: usize,
}

impl SpanRefresher {
    pub fn new(seed: usize) -> Self {
        Self { next: seed }
    }

    fn fresh(&mut self) -> Span {
        self.next += 1;
        Span::new(usize::MAX, self.next, self.next)
    }

    pub fn refresh_impl(&mut self, imp: &mut ImplBlock) {
        imp.span = self.fresh();
        for m in &mut imp.methods {
            self.refresh_fn(m);
        }
    }

    pub fn refresh_fn(&mut self, f: &mut FnDecl) {
        f.span = self.fresh();
        for p in &mut f.params {
            p.span = self.fresh();
        }
        if let Some(b) = &mut f.body {
            self.refresh_block(b);
        }
    }

    fn refresh_block(&mut self, b: &mut Block) {
        b.span = self.fresh();
        for s in &mut b.stmts {
            match s {
                Stmt::Let { pat, init, span, .. } => {
                    *span = self.fresh();
                    self.refresh_pat(pat);
                    if let Some(e) = init {
                        self.refresh_expr(e);
                    }
                }
                Stmt::Expr(e) | Stmt::ExprNoSemi(e) => self.refresh_expr(e),
                Stmt::Item(_) => {}
            }
        }
        if let Some(t) = &mut b.tail {
            self.refresh_expr(t);
        }
    }

    fn refresh_pat(&mut self, p: &mut Pattern) {
        p.span = self.fresh();
        match &mut p.kind {
            PatternKind::Tuple(ps) | PatternKind::Or(ps) | PatternKind::TupleStruct { elems: ps, .. } => {
                for x in ps {
                    self.refresh_pat(x);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (_, fp) in fields {
                    self.refresh_pat(fp);
                }
            }
            _ => {}
        }
    }

    fn refresh_expr(&mut self, e: &mut Expr) {
        e.span = self.fresh();
        match &mut e.kind {
            ExprKind::Unary { expr: x, .. }
            | ExprKind::Cast { expr: x, .. }
            | ExprKind::Ref { expr: x, .. }
            | ExprKind::Deref(x)
            | ExprKind::Try(x)
            | ExprKind::Await(x)
            | ExprKind::Field { expr: x, .. }
            | ExprKind::TupleIndex { expr: x, .. } => self.refresh_expr(x),
            ExprKind::Binary { left, right, .. }
            | ExprKind::Assign { target: left, value: right, .. }
            | ExprKind::Index { expr: left, index: right }
            | ExprKind::ArrayRepeat { value: left, count: right } => {
                self.refresh_expr(left);
                self.refresh_expr(right);
            }
            ExprKind::Call { callee, args } => {
                self.refresh_expr(callee);
                for a in args {
                    self.refresh_expr(a);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                self.refresh_expr(receiver);
                for a in args {
                    self.refresh_expr(a);
                }
            }
            ExprKind::Tuple(es) | ExprKind::Array(es) | ExprKind::MacroCall { args: es, .. } => {
                for x in es {
                    self.refresh_expr(x);
                }
            }
            ExprKind::StructLit { fields, rest, .. } => {
                for (_, fe) in fields {
                    self.refresh_expr(fe);
                }
                if let Some(r) = rest {
                    self.refresh_expr(r);
                }
            }
            ExprKind::Range { start, end, .. } => {
                if let Some(s) = start {
                    self.refresh_expr(s);
                }
                if let Some(en) = end {
                    self.refresh_expr(en);
                }
            }
            ExprKind::Block(b) | ExprKind::Loop { body: b, .. } => self.refresh_block(b),
            ExprKind::If { cond, then_branch, else_branch } => {
                self.refresh_expr(cond);
                self.refresh_block(then_branch);
                if let Some(eb) = else_branch {
                    self.refresh_expr(eb);
                }
            }
            ExprKind::IfLet { pat, expr: sc, then_branch, else_branch } => {
                self.refresh_pat(pat);
                self.refresh_expr(sc);
                self.refresh_block(then_branch);
                if let Some(eb) = else_branch {
                    self.refresh_expr(eb);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.refresh_expr(scrutinee);
                for a in arms {
                    a.span = self.fresh();
                    self.refresh_pat(&mut a.pat);
                    if let Some(g) = &mut a.guard {
                        self.refresh_expr(g);
                    }
                    self.refresh_expr(&mut a.body);
                }
            }
            ExprKind::While { cond, body, .. } => {
                self.refresh_expr(cond);
                self.refresh_block(body);
            }
            ExprKind::WhileLet { pat, expr: sc, body, .. } => {
                self.refresh_pat(pat);
                self.refresh_expr(sc);
                self.refresh_block(body);
            }
            ExprKind::For { pat, iter, body, .. } => {
                self.refresh_pat(pat);
                self.refresh_expr(iter);
                self.refresh_block(body);
            }
            ExprKind::Break { value: Some(v), .. } | ExprKind::Return(Some(v)) => {
                self.refresh_expr(v);
            }
            ExprKind::Closure { body, .. } => self.refresh_expr(body),
            _ => {}
        }
    }
}

