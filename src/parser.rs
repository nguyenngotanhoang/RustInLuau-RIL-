use crate::ast::*;
use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::span::Span;
use crate::token::{Token, TokenKind};

pub struct Parser<'a> {
    tokens: Vec<Token>,
    pos: usize,
    pending_gt: usize, // for splitting `>>` inside nested generics like Option<Vec<i32>>
    diags: &'a mut Diagnostics,
}

impl<'a> Parser<'a> {
    pub fn new(tokens: Vec<Token>, diags: &'a mut Diagnostics) -> Self {
        Self {
            tokens,
            pos: 0,
            pending_gt: 0,
            diags,
        }
    }

    pub fn parse_program(mut self) -> Program {
        let mut inner_attrs = Vec::new();
        while self.check(&TokenKind::Hash) && self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::Bang) {
            if let Some(attr) = self.parse_attribute(true) {
                inner_attrs.push(attr);
            }
        }

        let mut items = Vec::new();
        while !self.is_eof() {
            let before = self.pos;
            if let Some(item) = self.parse_item() {
                items.push(item);
            } else if self.pos == before {
                self.advance();
            }
        }

        Program { inner_attrs, items }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Eof)
    }

    fn check(&self, kind: &TokenKind) -> bool {
        &self.peek().kind == kind
    }

    fn check_ident_str(&self, s: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(name) if name == s)
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind, expected_desc: &str) -> Span {
        if self.check(kind) {
            self.advance().span
        } else {
            let sp = self.peek().span;
            self.diags.push(
                Diagnostic::error(
                    "E0001",
                    format!("expected {}, found `{:?}`", expected_desc, self.peek().kind),
                    sp,
                )
                .with_label(format!("expected {}", expected_desc)),
            );
            sp
        }
    }

    fn expect_ident(&mut self) -> Option<(String, Span)> {
        match self.peek().kind.clone() {
            TokenKind::Ident(s) => {
                let sp = self.advance().span;
                Some((s, sp))
            }
            TokenKind::SelfLower => {
                let sp = self.advance().span;
                Some(("self".to_string(), sp))
            }
            TokenKind::SelfUpper => {
                let sp = self.advance().span;
                Some(("Self".to_string(), sp))
            }
            _ => {
                let sp = self.peek().span;
                self.diags.push(
                    Diagnostic::error(
                        "E0001",
                        format!("expected identifier, found `{:?}`", self.peek().kind),
                        sp,
                    )
                    .with_label("expected identifier"),
                );
                None
            }
        }
    }

    fn check_gt(&self) -> bool {
        self.pending_gt > 0 || matches!(self.peek().kind, TokenKind::Gt | TokenKind::Shr)
    }

    fn expect_gt(&mut self) -> Span {
        if self.pending_gt > 0 {
            self.pending_gt -= 1;
            return self.peek().span;
        }
        match self.peek().kind {
            TokenKind::Gt => self.advance().span,
            TokenKind::Shr => {
                let sp = self.advance().span;
                self.pending_gt += 1;
                sp
            }
            _ => {
                let sp = self.peek().span;
                self.diags.push(Diagnostic::error(
                    "E0001",
                    format!("expected `>` to close generic arguments, found `{:?}`", self.peek().kind),
                    sp,
                ));
                sp
            }
        }
    }

    // ==================== ATTRIBUTES ====================

    fn parse_outer_attributes(&mut self) -> Vec<Attribute> {
        let mut attrs = Vec::new();
        while self.check(&TokenKind::Hash) && self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::LBracket) {
            if let Some(attr) = self.parse_attribute(false) {
                attrs.push(attr);
            }
        }
        attrs
    }

    fn parse_attribute(&mut self, inner: bool) -> Option<Attribute> {
        let start = self.expect(&TokenKind::Hash, "`#`");
        if inner {
            self.expect(&TokenKind::Bang, "`!`");
        }
        self.expect(&TokenKind::LBracket, "`[`");
        let (name, _) = self.expect_ident()?;
        let mut args = Vec::new();
        if self.eat(&TokenKind::LParen) {
            while !self.check(&TokenKind::RParen) && !self.is_eof() {
                if let Some((arg_name, _)) = self.expect_ident() {
                    if self.eat(&TokenKind::Eq) {
                        let val = match self.peek().kind.clone() {
                            TokenKind::Str(s) => {
                                self.advance();
                                s
                            }
                            TokenKind::Ident(s) => {
                                self.advance();
                                s
                            }
                            TokenKind::True => {
                                self.advance();
                                "true".to_string()
                            }
                            TokenKind::False => {
                                self.advance();
                                "false".to_string()
                            }
                            TokenKind::Int(v, _) => {
                                self.advance();
                                v.to_string()
                            }
                            _ => {
                                self.diags.push(Diagnostic::error(
                                    "E0001",
                                    "expected attribute value",
                                    self.peek().span,
                                ));
                                String::new()
                            }
                        };
                        args.push(AttrArg::NameValue(arg_name, val));
                    } else {
                        args.push(AttrArg::Ident(arg_name));
                    }
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "`)`");
        }
        let end = self.expect(&TokenKind::RBracket, "`]`");
        Some(Attribute {
            name,
            args,
            span: start.merge(end),
        })
    }

    // ==================== ITEMS ====================

    fn parse_item(&mut self) -> Option<Item> {
        let attrs = self.parse_outer_attributes();
        let is_pub = self.eat(&TokenKind::Pub);

        match &self.peek().kind {
            TokenKind::Fn | TokenKind::Async => self.parse_fn(attrs, is_pub, false).map(Item::Fn),
            TokenKind::Struct => self.parse_struct(attrs, is_pub).map(Item::Struct),
            TokenKind::Enum => self.parse_enum(attrs, is_pub).map(Item::Enum),
            TokenKind::Trait => self.parse_trait(attrs, is_pub).map(Item::Trait),
            TokenKind::Impl => self.parse_impl(attrs).map(Item::Impl),
            TokenKind::Const => self.parse_const(is_pub).map(Item::Const),
            TokenKind::Type => self.parse_type_alias(is_pub).map(Item::TypeAlias),
            TokenKind::Extern => self.parse_extern().map(Item::ExternBlock),
            TokenKind::Mod => self.parse_mod(is_pub).map(Item::Mod),
            TokenKind::Use => self.parse_use(is_pub).map(Item::Use),
            _ => {
                let sp = self.peek().span;
                self.diags.push(Diagnostic::error(
                    "E0001",
                    format!("expected item (`fn`, `struct`, `enum`, `trait`, `impl`, `const`, `type`, `mod`, `use`, `extern`), found `{:?}`", self.peek().kind),
                    sp,
                ));
                self.advance();
                None
            }
        }
    }

    fn parse_generics(&mut self) -> Vec<GenericParam> {
        let mut params = Vec::new();
        if !self.eat(&TokenKind::Lt) {
            return params;
        }
        while !self.check_gt() && !self.is_eof() {
            // Skip lifetime params like `'a` gracefully if someone writes them
            if matches!(self.peek().kind, TokenKind::Lifetime(_)) {
                self.advance();
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
                continue;
            }
            if let Some((name, sp)) = self.expect_ident() {
                let mut bounds = Vec::new();
                if self.eat(&TokenKind::Colon) {
                    loop {
                        if matches!(self.peek().kind, TokenKind::Lifetime(_)) {
                            self.advance();
                        } else if let Some((b, _)) = self.expect_ident() {
                            bounds.push(b);
                        }
                        if !self.eat(&TokenKind::Plus) {
                            break;
                        }
                    }
                }
                params.push(GenericParam { name, bounds, span: sp });
            } else {
                break;
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect_gt();
        params
    }

    fn parse_where_clause(&mut self, generics: &mut [GenericParam]) {
        if !self.eat(&TokenKind::Where) {
            return;
        }
        while !self.check(&TokenKind::LBrace) && !self.check(&TokenKind::Semi) && !self.is_eof() {
            let Some((name, _)) = self.expect_ident() else { break };
            self.expect(&TokenKind::Colon, "`:`");
            let mut bounds = Vec::new();
            loop {
                if let Some((b, _)) = self.expect_ident() {
                    bounds.push(b);
                }
                if !self.eat(&TokenKind::Plus) {
                    break;
                }
            }
            if let Some(gp) = generics.iter_mut().find(|g| g.name == name) {
                gp.bounds.extend(bounds);
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
    }

    fn parse_fn(&mut self, attrs: Vec<Attribute>, is_pub: bool, allow_no_body: bool) -> Option<FnDecl> {
        let async_start = if self.check(&TokenKind::Async) {
            Some(self.advance().span)
        } else {
            None
        };
        let is_async = async_start.is_some();
        let fn_sp = self.expect(&TokenKind::Fn, "`fn`");
        let start = async_start.unwrap_or(fn_sp);
        let (name, _) = self.expect_ident()?;
        let mut generics = self.parse_generics();
        self.expect(&TokenKind::LParen, "`(`");
        let params = self.parse_params();
        self.expect(&TokenKind::RParen, "`)`");

        let ret_ty = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type())
        } else {
            None
        };

        self.parse_where_clause(&mut generics);

        let (body, end) = if allow_no_body && self.check(&TokenKind::Semi) {
            let sp = self.advance().span;
            (None, sp)
        } else {
            let block = self.parse_block();
            let end = block.span;
            (Some(block), end)
        };

        Some(FnDecl {
            attrs,
            is_pub,
            is_async,
            name,
            generics,
            params,
            ret_ty,
            body,
            span: start.merge(end),
        })
    }

    fn parse_params(&mut self) -> Vec<Param> {
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.is_eof() {
            let start = self.peek().span;
            // Handle &self, &mut self, mut self, self
            if self.check(&TokenKind::Amp) {
                let next1 = self.peek_at(1).map(|t| &t.kind);
                let next2 = self.peek_at(2).map(|t| &t.kind);
                if next1 == Some(&TokenKind::SelfLower) {
                    self.advance();
                    let end = self.advance().span;
                    params.push(Param {
                        is_mut: false,
                        name: "self".to_string(),
                        ty: TypeExpr::Ref {
                            is_mut: false,
                            inner: Box::new(TypeExpr::SelfType(end)),
                            span: start.merge(end),
                        },
                        is_self: true,
                        self_kind: Some(SelfKind::Ref),
                        span: start.merge(end),
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                    continue;
                } else if next1 == Some(&TokenKind::Mut) && next2 == Some(&TokenKind::SelfLower) {
                    self.advance();
                    self.advance();
                    let end = self.advance().span;
                    params.push(Param {
                        is_mut: true,
                        name: "self".to_string(),
                        ty: TypeExpr::Ref {
                            is_mut: true,
                            inner: Box::new(TypeExpr::SelfType(end)),
                            span: start.merge(end),
                        },
                        is_self: true,
                        self_kind: Some(SelfKind::RefMut),
                        span: start.merge(end),
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                    continue;
                }
            }

            let is_mut = self.eat(&TokenKind::Mut);
            if self.check(&TokenKind::SelfLower) {
                let end = self.advance().span;
                let ty = if self.eat(&TokenKind::Colon) {
                    self.parse_type()
                } else {
                    TypeExpr::SelfType(end)
                };
                params.push(Param {
                    is_mut,
                    name: "self".to_string(),
                    ty,
                    is_self: true,
                    self_kind: Some(SelfKind::Value),
                    span: start.merge(end),
                });
            } else if let Some((name, _)) = self.expect_ident() {
                self.expect(&TokenKind::Colon, "`:`");
                let ty = self.parse_type();
                let end = ty.span();
                params.push(Param {
                    is_mut,
                    name,
                    ty,
                    is_self: false,
                    self_kind: None,
                    span: start.merge(end),
                });
            } else {
                break;
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        params
    }

    fn parse_struct(&mut self, attrs: Vec<Attribute>, is_pub: bool) -> Option<StructDecl> {
        let start = self.expect(&TokenKind::Struct, "`struct`");
        let (name, _) = self.expect_ident()?;
        let mut generics = self.parse_generics();
        self.parse_where_clause(&mut generics);

        let (kind, end) = if self.check(&TokenKind::LBrace) {
            self.advance();
            let mut fields = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                let f_start = self.peek().span;
                let f_pub = self.eat(&TokenKind::Pub);
                if let Some((f_name, _)) = self.expect_ident() {
                    self.expect(&TokenKind::Colon, "`:`");
                    let ty = self.parse_type();
                    let f_end = ty.span();
                    fields.push(FieldDecl {
                        is_pub: f_pub,
                        name: f_name,
                        ty,
                        span: f_start.merge(f_end),
                    });
                } else {
                    break;
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace, "`}`");
            (StructKind::Named(fields), end)
        } else if self.eat(&TokenKind::LParen) {
            let mut elems = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.is_eof() {
                let _ = self.eat(&TokenKind::Pub);
                elems.push(self.parse_type());
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen, "`)`");
            let end = self.expect(&TokenKind::Semi, "`;`");
            (StructKind::Tuple(elems), end)
        } else {
            let end = self.expect(&TokenKind::Semi, "`;`");
            (StructKind::Unit, end)
        };

        Some(StructDecl {
            attrs,
            is_pub,
            name,
            generics,
            kind,
            span: start.merge(end),
        })
    }

    fn parse_enum(&mut self, attrs: Vec<Attribute>, is_pub: bool) -> Option<EnumDecl> {
        let start = self.expect(&TokenKind::Enum, "`enum`");
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_generics();
        self.expect(&TokenKind::LBrace, "`{`");

        let mut variants = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let Some((v_name, v_start)) = self.expect_ident() else { break };
            let (kind, v_end) = if self.eat(&TokenKind::LParen) {
                let mut tys = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.is_eof() {
                    tys.push(self.parse_type());
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RParen, "`)`");
                (VariantKind::Tuple(tys), end)
            } else if self.eat(&TokenKind::LBrace) {
                let mut fields = Vec::new();
                while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                    let f_start = self.peek().span;
                    if let Some((f_name, _)) = self.expect_ident() {
                        self.expect(&TokenKind::Colon, "`:`");
                        let ty = self.parse_type();
                        let f_end = ty.span();
                        fields.push(FieldDecl {
                            is_pub: true,
                            name: f_name,
                            ty,
                            span: f_start.merge(f_end),
                        });
                    } else {
                        break;
                    }
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBrace, "`}`");
                (VariantKind::Struct(fields), end)
            } else {
                (VariantKind::Unit, v_start)
            };

            variants.push(EnumVariant {
                name: v_name,
                kind,
                span: v_start.merge(v_end),
            });

            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`");

        Some(EnumDecl {
            attrs,
            is_pub,
            name,
            generics,
            variants,
            span: start.merge(end),
        })
    }

    fn parse_trait(&mut self, attrs: Vec<Attribute>, is_pub: bool) -> Option<TraitDecl> {
        let start = self.expect(&TokenKind::Trait, "`trait`");
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_generics();
        self.expect(&TokenKind::LBrace, "`{`");

        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let m_attrs = self.parse_outer_attributes();
            let m_pub = self.eat(&TokenKind::Pub);
            if let Some(m) = self.parse_fn(m_attrs, m_pub, true) {
                methods.push(m);
            } else {
                self.advance();
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`");

        Some(TraitDecl {
            attrs,
            is_pub,
            name,
            generics,
            methods,
            span: start.merge(end),
        })
    }

    fn parse_impl(&mut self, attrs: Vec<Attribute>) -> Option<ImplBlock> {
        let start = self.expect(&TokenKind::Impl, "`impl`");
        let mut generics = self.parse_generics();
        let first_ty = self.parse_type();

        let (trait_name, target_ty) = if self.eat(&TokenKind::For) {
            let tname = match first_ty {
                TypeExpr::Path { segments, .. } => segments.last().cloned().unwrap_or_default(),
                _ => String::new(),
            };
            let target = self.parse_type();
            (Some(tname), target)
        } else {
            (None, first_ty)
        };

        self.parse_where_clause(&mut generics);
        self.expect(&TokenKind::LBrace, "`{`");

        let mut methods = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let m_attrs = self.parse_outer_attributes();
            let m_pub = self.eat(&TokenKind::Pub);
            if let Some(m) = self.parse_fn(m_attrs, m_pub, false) {
                methods.push(m);
            } else {
                self.advance();
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`");

        Some(ImplBlock {
            attrs,
            generics,
            trait_name,
            target_ty,
            methods,
            span: start.merge(end),
        })
    }

    fn parse_const(&mut self, is_pub: bool) -> Option<ConstDecl> {
        let start = self.expect(&TokenKind::Const, "`const`");
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::Colon, "`:`");
        let ty = self.parse_type();
        self.expect(&TokenKind::Eq, "`=`");
        let value = self.parse_expr(true);
        let end = self.expect(&TokenKind::Semi, "`;`");
        Some(ConstDecl {
            is_pub,
            name,
            ty,
            value,
            span: start.merge(end),
        })
    }

    fn parse_type_alias(&mut self, is_pub: bool) -> Option<TypeAliasDecl> {
        let start = self.expect(&TokenKind::Type, "`type`");
        let (name, _) = self.expect_ident()?;
        let generics = self.parse_generics();
        self.expect(&TokenKind::Eq, "`=`");
        let target = self.parse_type();
        let end = self.expect(&TokenKind::Semi, "`;`");
        Some(TypeAliasDecl {
            is_pub,
            name,
            generics,
            target,
            span: start.merge(end),
        })
    }

    fn parse_extern(&mut self) -> Option<ExternBlock> {
        let start = self.expect(&TokenKind::Extern, "`extern`");
        let abi = match self.peek().kind.clone() {
            TokenKind::Str(s) => {
                self.advance();
                s
            }
            _ => "luau".to_string(),
        };
        self.expect(&TokenKind::LBrace, "`{`");
        let mut items = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let attrs = self.parse_outer_attributes();
            let is_pub = self.eat(&TokenKind::Pub);
            if self.check(&TokenKind::Type) {
                let t_start = self.advance().span;
                let (name, _) = self.expect_ident()?;
                let mut methods = Vec::new();
                let t_end = if self.eat(&TokenKind::LBrace) {
                    while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                        let m_attrs = self.parse_outer_attributes();
                        let m_pub = self.eat(&TokenKind::Pub);
                        if let Some(m) = self.parse_extern_fn(m_attrs, m_pub) {
                            methods.push(m);
                        } else {
                            self.advance();
                        }
                    }
                    self.expect(&TokenKind::RBrace, "`}`")
                } else {
                    self.expect(&TokenKind::Semi, "`;`")
                };
                items.push(ExternItem::Type {
                    attrs,
                    is_pub,
                    name,
                    methods,
                    span: t_start.merge(t_end),
                });
            } else if self.check(&TokenKind::Fn) {
                if let Some(f) = self.parse_extern_fn(attrs, is_pub) {
                    items.push(ExternItem::Fn(f));
                }
            } else if self.check_ident_str("static") {
                let s_start = self.advance().span;
                let (name, _) = self.expect_ident()?;
                self.expect(&TokenKind::Colon, "`:`");
                let ty = self.parse_type();
                let s_end = self.expect(&TokenKind::Semi, "`;`");
                items.push(ExternItem::Static {
                    attrs,
                    is_pub,
                    name,
                    ty,
                    span: s_start.merge(s_end),
                });
            } else {
                self.diags.push(Diagnostic::error(
                    "E0001",
                    "expected `fn`, `type`, or `static` inside `extern` block",
                    self.peek().span,
                ));
                self.advance();
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`");
        Some(ExternBlock {
            abi,
            items,
            span: start.merge(end),
        })
    }

    fn parse_extern_fn(&mut self, attrs: Vec<Attribute>, is_pub: bool) -> Option<ExternFn> {
        let start = self.expect(&TokenKind::Fn, "`fn`");
        let (name, _) = self.expect_ident()?;
        self.expect(&TokenKind::LParen, "`(`");
        let params = self.parse_params();
        self.expect(&TokenKind::RParen, "`)`");
        let ret_ty = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type())
        } else {
            None
        };
        let end = self.expect(&TokenKind::Semi, "`;`");
        Some(ExternFn {
            attrs,
            is_pub,
            name,
            params,
            ret_ty,
            span: start.merge(end),
        })
    }

    fn parse_mod(&mut self, is_pub: bool) -> Option<ModDecl> {
        let start = self.expect(&TokenKind::Mod, "`mod`");
        let (name, _) = self.expect_ident()?;
        let (items, end) = if self.eat(&TokenKind::LBrace) {
            let mut inner = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                if let Some(it) = self.parse_item() {
                    inner.push(it);
                }
            }
            let end = self.expect(&TokenKind::RBrace, "`}`");
            (Some(inner), end)
        } else {
            let end = self.expect(&TokenKind::Semi, "`;`");
            (None, end)
        };
        Some(ModDecl {
            is_pub,
            name,
            items,
            span: start.merge(end),
        })
    }

    fn parse_use(&mut self, is_pub: bool) -> Option<UseDecl> {
        let start = self.expect(&TokenKind::Use, "`use`");
        let mut path = Vec::new();
        let mut glob = false;
        let mut group = Vec::new();
        let mut alias = None;

        if let Some((first, _)) = self.expect_ident() {
            path.push(first);
        }
        while self.eat(&TokenKind::ColonColon) {
            if self.eat(&TokenKind::Star) {
                glob = true;
                break;
            } else if self.eat(&TokenKind::LBrace) {
                while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                    if let Some((g, _)) = self.expect_ident() {
                        group.push(g);
                    }
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RBrace, "`}`");
                break;
            } else if let Some((seg, _)) = self.expect_ident() {
                path.push(seg);
            } else {
                break;
            }
        }
        if self.eat(&TokenKind::As) {
            if let Some((a, _)) = self.expect_ident() {
                alias = Some(a);
            }
        }
        let end = self.expect(&TokenKind::Semi, "`;`");
        Some(UseDecl {
            is_pub,
            path,
            alias,
            glob,
            group,
            span: start.merge(end),
        })
    }

    // ==================== TYPES ====================

    fn parse_type(&mut self) -> TypeExpr {
        let start = self.peek().span;
        if self.eat(&TokenKind::Amp) {
            // Optional lifetime `'a`
            if matches!(self.peek().kind, TokenKind::Lifetime(_)) {
                self.advance();
            }
            let is_mut = self.eat(&TokenKind::Mut);
            let inner = self.parse_type();
            let end = inner.span();
            return TypeExpr::Ref {
                is_mut,
                inner: Box::new(inner),
                span: start.merge(end),
            };
        }

        if self.eat(&TokenKind::LParen) {
            if self.eat(&TokenKind::RParen) {
                return TypeExpr::Unit(start.merge(self.peek().span));
            }
            let first = self.parse_type();
            if self.eat(&TokenKind::Comma) {
                let mut elems = vec![first];
                while !self.check(&TokenKind::RParen) && !self.is_eof() {
                    elems.push(self.parse_type());
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RParen, "`)`");
                return TypeExpr::Tuple(elems, start.merge(end));
            }
            self.expect(&TokenKind::RParen, "`)`");
            return first;
        }

        if self.eat(&TokenKind::LBracket) {
            let elem = self.parse_type();
            let len = if self.eat(&TokenKind::Semi) {
                match self.peek().kind.clone() {
                    TokenKind::Int(n, _) => {
                        self.advance();
                        n.max(0) as usize
                    }
                    _ => {
                        self.diags.push(Diagnostic::error(
                            "E0001",
                            "expected array length integer",
                            self.peek().span,
                        ));
                        0
                    }
                }
            } else {
                0
            };
            let end = self.expect(&TokenKind::RBracket, "`]`");
            return TypeExpr::Array {
                elem: Box::new(elem),
                len,
                span: start.merge(end),
            };
        }

        if self.eat(&TokenKind::Fn) {
            self.expect(&TokenKind::LParen, "`(`");
            let mut params = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.is_eof() {
                params.push(self.parse_type());
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let rparen = self.expect(&TokenKind::RParen, "`)`");
            let (ret, end) = if self.eat(&TokenKind::Arrow) {
                let r = self.parse_type();
                let sp = r.span();
                (r, sp)
            } else {
                (TypeExpr::Unit(rparen), rparen)
            };
            return TypeExpr::Fn {
                params,
                ret: Box::new(ret),
                span: start.merge(end),
            };
        }

        if self.eat(&TokenKind::SelfUpper) {
            return TypeExpr::SelfType(start);
        }

        if self.check_ident_str("_") {
            let sp = self.advance().span;
            return TypeExpr::Infer(sp);
        }

        let mut segments = Vec::new();
        let mut end = start;
        if let Some((seg, sp)) = self.expect_ident() {
            segments.push(seg);
            end = sp;
        }
        while self.eat(&TokenKind::ColonColon) {
            if let Some((seg, sp)) = self.expect_ident() {
                segments.push(seg);
                end = sp;
            } else {
                break;
            }
        }
        let mut args = Vec::new();
        if self.eat(&TokenKind::Lt) {
            while !self.check_gt() && !self.is_eof() {
                args.push(self.parse_type());
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            end = self.expect_gt();
        }

        TypeExpr::Path {
            segments,
            args,
            span: start.merge(end),
        }
    }

    // ==================== BLOCKS & STATEMENTS ====================

    fn parse_block(&mut self) -> Block {
        let start = self.expect(&TokenKind::LBrace, "`{`");
        let mut stmts = Vec::new();
        let mut tail = None;

        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            if self.eat(&TokenKind::Semi) {
                continue;
            }

            if self.check(&TokenKind::Let) {
                stmts.push(self.parse_let_stmt());
                continue;
            }

            if matches!(
                self.peek().kind,
                TokenKind::Fn
                | TokenKind::Async
                | TokenKind::Struct
                | TokenKind::Enum
                | TokenKind::Const
                | TokenKind::Type
                | TokenKind::Use
            ) {
                if let Some(item) = self.parse_item() {
                    stmts.push(Stmt::Item(Box::new(item)));
                }
                continue;
            }

            let expr = self.parse_expr(true);
            let is_block_like = is_block_like_expr(&expr.kind);

            if self.eat(&TokenKind::Semi) {
                stmts.push(Stmt::Expr(expr));
            } else if self.check(&TokenKind::RBrace) {
                tail = Some(Box::new(expr));
                break;
            } else if is_block_like {
                stmts.push(Stmt::ExprNoSemi(expr));
            } else {
                let sp = self.peek().span;
                self.diags.push(
                    Diagnostic::error(
                        "E0001",
                        "expected `;` after statement",
                        sp,
                    )
                    .with_help("add a semicolon `;` at the end of the statement"),
                );
                stmts.push(Stmt::Expr(expr));
            }
        }

        let end = self.expect(&TokenKind::RBrace, "`}`");
        Block {
            stmts,
            tail,
            span: start.merge(end),
        }
    }

    fn parse_let_stmt(&mut self) -> Stmt {
        let start = self.expect(&TokenKind::Let, "`let`");
        let pat = self.parse_pattern();
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type())
        } else {
            None
        };
        let init = if self.eat(&TokenKind::Eq) {
            Some(self.parse_expr(true))
        } else {
            None
        };
        let end = self.expect(&TokenKind::Semi, "`;`");
        Stmt::Let {
            pat,
            ty,
            init,
            span: start.merge(end),
        }
    }

    // ==================== PATTERNS ====================

    fn parse_pattern(&mut self) -> Pattern {
        let first = self.parse_single_pattern();
        if self.check(&TokenKind::Pipe) {
            let mut alts = vec![first];
            while self.eat(&TokenKind::Pipe) {
                alts.push(self.parse_single_pattern());
            }
            let sp = alts.first().unwrap().span.merge(alts.last().unwrap().span);
            Pattern {
                kind: PatternKind::Or(alts),
                span: sp,
            }
        } else {
            first
        }
    }

    fn parse_single_pattern(&mut self) -> Pattern {
        let start = self.peek().span;

        if self.eat(&TokenKind::LParen) {
            let mut elems = Vec::new();
            while !self.check(&TokenKind::RParen) && !self.is_eof() {
                elems.push(self.parse_pattern());
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RParen, "`)`");
            return Pattern {
                kind: PatternKind::Tuple(elems),
                span: start.merge(end),
            };
        }

        if self.check(&TokenKind::True) {
            let sp = self.advance().span;
            return Pattern {
                kind: PatternKind::Bool(true),
                span: sp,
            };
        }
        if self.check(&TokenKind::False) {
            let sp = self.advance().span;
            return Pattern {
                kind: PatternKind::Bool(false),
                span: sp,
            };
        }
        if let TokenKind::Str(s) = self.peek().kind.clone() {
            let sp = self.advance().span;
            return Pattern {
                kind: PatternKind::Str(s),
                span: sp,
            };
        }

        // Negative or positive integer / range pattern
        if self.check(&TokenKind::Minus) || matches!(self.peek().kind, TokenKind::Int(_, _) | TokenKind::Float(_, _)) {
            let neg = self.eat(&TokenKind::Minus);
            match self.peek().kind.clone() {
                TokenKind::Int(v, _) => {
                    let sp = self.advance().span;
                    let val = if neg { -v } else { v };
                    if self.check(&TokenKind::DotDotEq) || self.check(&TokenKind::DotDot) {
                        let inclusive = self.eat(&TokenKind::DotDotEq);
                        if !inclusive {
                            self.advance();
                        }
                        let neg2 = self.eat(&TokenKind::Minus);
                        let end_val = match self.peek().kind.clone() {
                            TokenKind::Int(v2, _) => {
                                self.advance();
                                if neg2 { -v2 } else { v2 }
                            }
                            _ => 0,
                        };
                        return Pattern {
                            kind: PatternKind::Range {
                                start: val,
                                end: end_val,
                                inclusive,
                            },
                            span: start.merge(self.peek().span),
                        };
                    }
                    return Pattern {
                        kind: PatternKind::Int(val),
                        span: start.merge(sp),
                    };
                }
                TokenKind::Float(v, _) => {
                    let sp = self.advance().span;
                    let val = if neg { -v } else { v };
                    return Pattern {
                        kind: PatternKind::Float(val),
                        span: start.merge(sp),
                    };
                }
                _ => {}
            }
        }

        if self.check_ident_str("_") {
            let sp = self.advance().span;
            return Pattern {
                kind: PatternKind::Wildcard,
                span: sp,
            };
        }

        let _is_ref = self.eat(&TokenKind::Ref);
        let is_mut = self.eat(&TokenKind::Mut);

        if let Some((first, mut end)) = self.expect_ident() {
            let mut path = vec![first];
            while self.eat(&TokenKind::ColonColon) {
                if let Some((seg, sp)) = self.expect_ident() {
                    path.push(seg);
                    end = sp;
                } else {
                    break;
                }
            }

            // Tuple struct / enum tuple variant pattern: Some(x), Action::Move(x, y)
            if self.eat(&TokenKind::LParen) {
                let mut elems = Vec::new();
                while !self.check(&TokenKind::RParen) && !self.is_eof() {
                    elems.push(self.parse_pattern());
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let rp = self.expect(&TokenKind::RParen, "`)`");
                return Pattern {
                    kind: PatternKind::TupleStruct { path, elems },
                    span: start.merge(rp),
                };
            }

            // Struct / enum struct variant pattern: Player { hp, name: n, .. }
            if self.eat(&TokenKind::LBrace) {
                let mut fields = Vec::new();
                let mut has_rest = false;
                while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                    if self.eat(&TokenKind::DotDot) {
                        has_rest = true;
                        let _ = self.eat(&TokenKind::Comma);
                        break;
                    }
                    let f_mut = self.eat(&TokenKind::Mut);
                    if let Some((fname, fsp)) = self.expect_ident() {
                        let fpat = if self.eat(&TokenKind::Colon) {
                            self.parse_pattern()
                        } else {
                            Pattern {
                                kind: PatternKind::Ident {
                                    is_mut: f_mut,
                                    name: fname.clone(),
                                },
                                span: fsp,
                            }
                        };
                        fields.push((fname, fpat));
                    } else {
                        break;
                    }
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let rb = self.expect(&TokenKind::RBrace, "`}`");
                return Pattern {
                    kind: PatternKind::Struct {
                        path,
                        fields,
                        has_rest,
                    },
                    span: start.merge(rb),
                };
            }

            // Multi-segment path (Enum::Variant) or built-in None
            if path.len() > 1 || path[0] == "None" {
                return Pattern {
                    kind: PatternKind::Path(path),
                    span: start.merge(end),
                };
            }

            return Pattern {
                kind: PatternKind::Ident {
                    is_mut,
                    name: path.remove(0),
                },
                span: start.merge(end),
            };
        }

        Pattern {
            kind: PatternKind::Wildcard,
            span: start,
        }
    }

    // ==================== EXPRESSIONS (PRATT) ====================

    fn parse_expr(&mut self, allow_struct_lit: bool) -> Expr {
        self.parse_assign_expr(allow_struct_lit)
    }

    fn parse_assign_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let left = self.parse_range_expr(allow_struct_lit);
        let op = match self.peek().kind {
            TokenKind::Eq => Some(AssignOp::Assign),
            TokenKind::PlusEq => Some(AssignOp::AddAssign),
            TokenKind::MinusEq => Some(AssignOp::SubAssign),
            TokenKind::StarEq => Some(AssignOp::MulAssign),
            TokenKind::SlashEq => Some(AssignOp::DivAssign),
            TokenKind::PercentEq => Some(AssignOp::RemAssign),
            TokenKind::AmpEq => Some(AssignOp::BitAndAssign),
            TokenKind::PipeEq => Some(AssignOp::BitOrAssign),
            TokenKind::CaretEq => Some(AssignOp::BitXorAssign),
            TokenKind::ShlEq => Some(AssignOp::ShlAssign),
            TokenKind::ShrEq => Some(AssignOp::ShrAssign),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let right = self.parse_assign_expr(allow_struct_lit);
            let span = left.span.merge(right.span);
            return Expr {
                kind: ExprKind::Assign {
                    op,
                    target: Box::new(left),
                    value: Box::new(right),
                },
                span,
            };
        }
        left
    }

    fn parse_range_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let start_sp = self.peek().span;
        if self.check(&TokenKind::DotDot) || self.check(&TokenKind::DotDotEq) {
            let inclusive = self.eat(&TokenKind::DotDotEq);
            if !inclusive {
                self.advance();
            }
            let end_expr = if can_start_expr(&self.peek().kind) {
                Some(Box::new(self.parse_binary_expr(0, allow_struct_lit)))
            } else {
                None
            };
            let end_sp = end_expr.as_ref().map(|e| e.span).unwrap_or(start_sp);
            return Expr {
                kind: ExprKind::Range {
                    start: None,
                    end: end_expr,
                    inclusive,
                },
                span: start_sp.merge(end_sp),
            };
        }

        let left = self.parse_binary_expr(0, allow_struct_lit);
        if self.check(&TokenKind::DotDot) || self.check(&TokenKind::DotDotEq) {
            let inclusive = self.eat(&TokenKind::DotDotEq);
            if !inclusive {
                self.advance();
            }
            let end_expr = if can_start_expr(&self.peek().kind) {
                Some(Box::new(self.parse_binary_expr(0, allow_struct_lit)))
            } else {
                None
            };
            let end_sp = end_expr.as_ref().map(|e| e.span).unwrap_or(left.span);
            return Expr {
                kind: ExprKind::Range {
                    start: Some(Box::new(left)),
                    end: end_expr,
                    inclusive,
                },
                span: start_sp.merge(end_sp),
            };
        }
        left
    }

    fn parse_binary_expr(&mut self, min_prec: u8, allow_struct_lit: bool) -> Expr {
        let mut left = self.parse_cast_expr(allow_struct_lit);
        loop {
            let Some((op, prec)) = peek_bin_op(&self.peek().kind) else { break };
            if prec < min_prec {
                break;
            }
            self.advance();
            let right = self.parse_binary_expr(prec + 1, allow_struct_lit);
            let span = left.span.merge(right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        left
    }

    fn parse_cast_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let mut expr = self.parse_unary_expr(allow_struct_lit);
        while self.eat(&TokenKind::As) {
            let ty = self.parse_type();
            let span = expr.span.merge(ty.span());
            expr = Expr {
                kind: ExprKind::Cast {
                    expr: Box::new(expr),
                    ty,
                },
                span,
            };
        }
        expr
    }

    fn parse_unary_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let start = self.peek().span;
        match self.peek().kind {
            TokenKind::Minus => {
                self.advance();
                let expr = self.parse_unary_expr(allow_struct_lit);
                let span = start.merge(expr.span);
                Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    span,
                }
            }
            TokenKind::Bang => {
                self.advance();
                let expr = self.parse_unary_expr(allow_struct_lit);
                let span = start.merge(expr.span);
                Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    },
                    span,
                }
            }
            TokenKind::Amp => {
                self.advance();
                let is_mut = self.eat(&TokenKind::Mut);
                let expr = self.parse_unary_expr(allow_struct_lit);
                let span = start.merge(expr.span);
                Expr {
                    kind: ExprKind::Ref {
                        is_mut,
                        expr: Box::new(expr),
                    },
                    span,
                }
            }
            TokenKind::Star => {
                self.advance();
                let expr = self.parse_unary_expr(allow_struct_lit);
                let span = start.merge(expr.span);
                Expr {
                    kind: ExprKind::Deref(Box::new(expr)),
                    span,
                }
            }
            _ => self.parse_postfix_expr(allow_struct_lit),
        }
    }

    fn parse_postfix_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let mut expr = self.parse_primary_expr(allow_struct_lit);
        loop {
            match self.peek().kind {
                TokenKind::LParen => {
                    self.advance();
                    let args = self.parse_call_args(&TokenKind::RParen);
                    let end = self.expect(&TokenKind::RParen, "`)`");
                    let span = expr.span.merge(end);
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::LBracket => {
                    self.advance();
                    let idx = self.parse_expr(true);
                    let end = self.expect(&TokenKind::RBracket, "`]`");
                    let span = expr.span.merge(end);
                    expr = Expr {
                        kind: ExprKind::Index {
                            expr: Box::new(expr),
                            index: Box::new(idx),
                        },
                        span,
                    };
                }
                TokenKind::Dot => {
                    self.advance();
                    match self.peek().kind.clone() {
                        TokenKind::Await => {
                            let end = self.advance().span;
                            let span = expr.span.merge(end);
                            expr = Expr {
                                kind: ExprKind::Await(Box::new(expr)),
                                span,
                            };
                        }
                        TokenKind::Int(idx, None) => {
                            let end = self.advance().span;
                            let span = expr.span.merge(end);
                            expr = Expr {
                                kind: ExprKind::TupleIndex {
                                    expr: Box::new(expr),
                                    index: idx.max(0) as usize,
                                },
                                span,
                            };
                        }
                        _ => {
                            let Some((field, fsp)) = self.expect_ident() else { break };
                            let mut turbofish = Vec::new();
                            if self.check(&TokenKind::ColonColon)
                                && self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::Lt)
                            {
                                self.advance(); // ::
                                self.advance(); // <
                                while !self.check_gt() && !self.is_eof() {
                                    turbofish.push(self.parse_type());
                                    if !self.eat(&TokenKind::Comma) {
                                        break;
                                    }
                                }
                                self.expect_gt();
                            }
                            if self.eat(&TokenKind::LParen) {
                                let args = self.parse_call_args(&TokenKind::RParen);
                                let end = self.expect(&TokenKind::RParen, "`)`");
                                let span = expr.span.merge(end);
                                expr = Expr {
                                    kind: ExprKind::MethodCall {
                                        receiver: Box::new(expr),
                                        method: field,
                                        turbofish,
                                        args,
                                    },
                                    span,
                                };
                            } else {
                                let span = expr.span.merge(fsp);
                                expr = Expr {
                                    kind: ExprKind::Field {
                                        expr: Box::new(expr),
                                        field,
                                    },
                                    span,
                                };
                            }
                        }
                    }
                }
                TokenKind::Question => {
                    let end = self.advance().span;
                    let span = expr.span.merge(end);
                    expr = Expr {
                        kind: ExprKind::Try(Box::new(expr)),
                        span,
                    };
                }
                _ => break,
            }
        }
        expr
    }

    fn parse_call_args(&mut self, close: &TokenKind) -> Vec<Expr> {
        let mut args = Vec::new();
        while !self.check(close) && !self.is_eof() {
            args.push(self.parse_expr(true));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        args
    }

    fn parse_primary_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let start = self.peek().span;

        // Labeled loop: `'outer: loop { ... }` / `'outer: for ...` / `'outer: while ...`
        if let TokenKind::Lifetime(label) = self.peek().kind.clone() {
            if self.peek_at(1).map(|t| &t.kind) == Some(&TokenKind::Colon) {
                self.advance();
                self.advance();
                return match self.peek().kind {
                    TokenKind::Loop => self.parse_loop(Some(label)),
                    TokenKind::While => self.parse_while(Some(label)),
                    TokenKind::For => self.parse_for(Some(label)),
                    _ => {
                        self.diags.push(Diagnostic::error(
                            "E0001",
                            "expected `loop`, `while`, or `for` after loop label",
                            self.peek().span,
                        ));
                        Expr {
                            kind: ExprKind::Unit,
                            span: start,
                        }
                    }
                };
            }
        }

        match self.peek().kind.clone() {
            TokenKind::Int(v, suf) => {
                let sp = self.advance().span;
                Expr {
                    kind: ExprKind::Int(v, suf),
                    span: sp,
                }
            }
            TokenKind::Float(v, suf) => {
                let sp = self.advance().span;
                Expr {
                    kind: ExprKind::Float(v, suf),
                    span: sp,
                }
            }
            TokenKind::True => {
                let sp = self.advance().span;
                Expr {
                    kind: ExprKind::Bool(true),
                    span: sp,
                }
            }
            TokenKind::False => {
                let sp = self.advance().span;
                Expr {
                    kind: ExprKind::Bool(false),
                    span: sp,
                }
            }
            TokenKind::Str(s) => {
                let sp = self.advance().span;
                Expr {
                    kind: ExprKind::Str(s),
                    span: sp,
                }
            }
            TokenKind::Char(c) => {
                let sp = self.advance().span;
                Expr {
                    kind: ExprKind::Char(c),
                    span: sp,
                }
            }
            TokenKind::LParen => {
                self.advance();
                if self.check(&TokenKind::RParen) {
                    let end = self.advance().span;
                    return Expr {
                        kind: ExprKind::Unit,
                        span: start.merge(end),
                    };
                }
                let first = self.parse_expr(true);
                if self.eat(&TokenKind::Comma) {
                    let mut elems = vec![first];
                    while !self.check(&TokenKind::RParen) && !self.is_eof() {
                        elems.push(self.parse_expr(true));
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen, "`)`");
                    Expr {
                        kind: ExprKind::Tuple(elems),
                        span: start.merge(end),
                    }
                } else {
                    self.expect(&TokenKind::RParen, "`)`");
                    first
                }
            }
            TokenKind::LBracket => {
                self.advance();
                if self.check(&TokenKind::RBracket) {
                    let end = self.advance().span;
                    return Expr {
                        kind: ExprKind::Array(Vec::new()),
                        span: start.merge(end),
                    };
                }
                let first = self.parse_expr(true);
                if self.eat(&TokenKind::Semi) {
                    let count = self.parse_expr(true);
                    let end = self.expect(&TokenKind::RBracket, "`]`");
                    Expr {
                        kind: ExprKind::ArrayRepeat {
                            value: Box::new(first),
                            count: Box::new(count),
                        },
                        span: start.merge(end),
                    }
                } else {
                    let mut elems = vec![first];
                    while self.eat(&TokenKind::Comma) {
                        if self.check(&TokenKind::RBracket) {
                            break;
                        }
                        elems.push(self.parse_expr(true));
                    }
                    let end = self.expect(&TokenKind::RBracket, "`]`");
                    Expr {
                        kind: ExprKind::Array(elems),
                        span: start.merge(end),
                    }
                }
            }
            TokenKind::LBrace => {
                let block = self.parse_block();
                let sp = block.span;
                Expr {
                    kind: ExprKind::Block(block),
                    span: sp,
                }
            }
            TokenKind::If => self.parse_if(),
            TokenKind::Match => self.parse_match(),
            TokenKind::Loop => self.parse_loop(None),
            TokenKind::While => self.parse_while(None),
            TokenKind::For => self.parse_for(None),
            TokenKind::Break => {
                self.advance();
                let label = if let TokenKind::Lifetime(l) = self.peek().kind.clone() {
                    self.advance();
                    Some(l)
                } else {
                    None
                };
                let value = if can_start_expr(&self.peek().kind) {
                    Some(Box::new(self.parse_expr(allow_struct_lit)))
                } else {
                    None
                };
                let end = value.as_ref().map(|v| v.span).unwrap_or(start);
                Expr {
                    kind: ExprKind::Break { label, value },
                    span: start.merge(end),
                }
            }
            TokenKind::Continue => {
                self.advance();
                let label = if let TokenKind::Lifetime(l) = self.peek().kind.clone() {
                    self.advance();
                    Some(l)
                } else {
                    None
                };
                Expr {
                    kind: ExprKind::Continue { label },
                    span: start,
                }
            }
            TokenKind::Return => {
                self.advance();
                let value = if can_start_expr(&self.peek().kind) {
                    Some(Box::new(self.parse_expr(true)))
                } else {
                    None
                };
                let end = value.as_ref().map(|v| v.span).unwrap_or(start);
                Expr {
                    kind: ExprKind::Return(value),
                    span: start.merge(end),
                }
            }
            TokenKind::PipePipe | TokenKind::Pipe => self.parse_closure(allow_struct_lit),
            TokenKind::Ident(_) | TokenKind::SelfLower | TokenKind::SelfUpper => {
                self.parse_ident_or_path_expr(allow_struct_lit)
            }
            _ => {
                let sp = self.peek().span;
                self.diags.push(Diagnostic::error(
                    "E0001",
                    format!("expected expression, found `{:?}`", self.peek().kind),
                    sp,
                ));
                self.advance();
                Expr {
                    kind: ExprKind::Unit,
                    span: sp,
                }
            }
        }
    }

    fn parse_closure(&mut self, allow_struct_lit: bool) -> Expr {
        let start = self.peek().span;
        let mut params = Vec::new();
        if self.eat(&TokenKind::PipePipe) {
            // 0-arg closure: || body
        } else {
            self.expect(&TokenKind::Pipe, "`|`");
            while !self.check(&TokenKind::Pipe) && !self.is_eof() {
                if let Some((pname, _)) = self.expect_ident() {
                    let pty = if self.eat(&TokenKind::Colon) {
                        Some(self.parse_type())
                    } else {
                        None
                    };
                    params.push((pname, pty));
                } else {
                    break;
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::Pipe, "`|`");
        }
        let ret_ty = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type())
        } else {
            None
        };
        let body = self.parse_expr(allow_struct_lit);
        let span = start.merge(body.span);
        Expr {
            kind: ExprKind::Closure {
                params,
                ret_ty,
                body: Box::new(body),
            },
            span,
        }
    }

    fn parse_ident_or_path_expr(&mut self, allow_struct_lit: bool) -> Expr {
        let (first, start) = self.expect_ident().unwrap();
        let mut end = start;

        // Macro call: `println!(...)`, `vec![...]`, `matches!(expr, pat)`
        if self.check(&TokenKind::Bang) {
            self.advance();
            let close = if self.eat(&TokenKind::LParen) {
                TokenKind::RParen
            } else if self.eat(&TokenKind::LBracket) {
                TokenKind::RBracket
            } else {
                self.expect(&TokenKind::LBrace, "`(`, `[`, or `{`");
                TokenKind::RBrace
            };

            if first == "matches" {
                let scrutinee = self.parse_expr(true);
                self.expect(&TokenKind::Comma, "`,`");
                let pat = self.parse_pattern();
                let _ = self.eat(&TokenKind::Comma);
                let end_sp = self.expect(&close, "closing delimiter");
                return Expr {
                    kind: ExprKind::MacroCall {
                        name: first,
                        args: vec![scrutinee],
                        match_pat: Some(pat),
                    },
                    span: start.merge(end_sp),
                };
            }

            // Handle `vec![val; count]`
            if first == "vec" && !self.check(&close) {
                let first_arg = self.parse_expr(true);
                if self.eat(&TokenKind::Semi) {
                    let count = self.parse_expr(true);
                    let end_sp = self.expect(&close, "closing delimiter");
                    return Expr {
                        kind: ExprKind::MacroCall {
                            name: "vec_repeat".to_string(),
                            args: vec![first_arg, count],
                            match_pat: None,
                        },
                        span: start.merge(end_sp),
                    };
                }
                let mut args = vec![first_arg];
                while self.eat(&TokenKind::Comma) {
                    if self.check(&close) {
                        break;
                    }
                    args.push(self.parse_expr(true));
                }
                let end_sp = self.expect(&close, "closing delimiter");
                return Expr {
                    kind: ExprKind::MacroCall {
                        name: first,
                        args,
                        match_pat: None,
                    },
                    span: start.merge(end_sp),
                };
            }

            let args = self.parse_call_args(&close);
            let end_sp = self.expect(&close, "closing delimiter");
            return Expr {
                kind: ExprKind::MacroCall {
                    name: first,
                    args,
                    match_pat: None,
                },
                span: start.merge(end_sp),
            };
        }

        let mut segments = vec![first];
        let mut turbofish = Vec::new();
        while self.eat(&TokenKind::ColonColon) {
            if self.eat(&TokenKind::Lt) {
                while !self.check_gt() && !self.is_eof() {
                    turbofish.push(self.parse_type());
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                end = self.expect_gt();
            } else if let Some((seg, sp)) = self.expect_ident() {
                segments.push(seg);
                end = sp;
            } else {
                break;
            }
        }

        // Struct literal: `Point { x: 1, y: 2 }` or `Action::Attack { target_id: 1, damage: 5.0 }`
        let looks_like_type_path = segments
            .last()
            .and_then(|s| s.chars().next())
            .map_or(false, |c| c.is_ascii_uppercase());

        if allow_struct_lit && looks_like_type_path && self.check(&TokenKind::LBrace) {
            self.advance();
            let mut fields = Vec::new();
            let mut rest = None;
            while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                if self.eat(&TokenKind::DotDot) {
                    rest = Some(Box::new(self.parse_expr(true)));
                    let _ = self.eat(&TokenKind::Comma);
                    break;
                }
                if let Some((fname, fsp)) = self.expect_ident() {
                    let fval = if self.eat(&TokenKind::Colon) {
                        self.parse_expr(true)
                    } else {
                        // Field init shorthand: `Point { x, y }`
                        Expr {
                            kind: ExprKind::Ident(fname.clone()),
                            span: fsp,
                        }
                    };
                    fields.push((fname, fval));
                } else {
                    break;
                }
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let rb = self.expect(&TokenKind::RBrace, "`}`");
            return Expr {
                kind: ExprKind::StructLit {
                    path: segments,
                    fields,
                    rest,
                },
                span: start.merge(rb),
            };
        }

        if segments.len() == 1 && turbofish.is_empty() {
            Expr {
                kind: ExprKind::Ident(segments.remove(0)),
                span: start.merge(end),
            }
        } else {
            Expr {
                kind: ExprKind::Path(segments, turbofish),
                span: start.merge(end),
            }
        }
    }

    fn parse_if(&mut self) -> Expr {
        let start = self.expect(&TokenKind::If, "`if`");
        if self.eat(&TokenKind::Let) {
            let pat = self.parse_pattern();
            self.expect(&TokenKind::Eq, "`=`");
            let expr = self.parse_expr(false);
            let then_branch = self.parse_block();
            let mut end = then_branch.span;
            let else_branch = if self.eat(&TokenKind::Else) {
                let eb = if self.check(&TokenKind::If) {
                    self.parse_if()
                } else {
                    let b = self.parse_block();
                    let sp = b.span;
                    Expr {
                        kind: ExprKind::Block(b),
                        span: sp,
                    }
                };
                end = eb.span;
                Some(Box::new(eb))
            } else {
                None
            };
            return Expr {
                kind: ExprKind::IfLet {
                    pat,
                    expr: Box::new(expr),
                    then_branch,
                    else_branch,
                },
                span: start.merge(end),
            };
        }

        let cond = self.parse_expr(false);
        let then_branch = self.parse_block();
        let mut end = then_branch.span;
        let else_branch = if self.eat(&TokenKind::Else) {
            let eb = if self.check(&TokenKind::If) {
                self.parse_if()
            } else {
                let b = self.parse_block();
                let sp = b.span;
                Expr {
                    kind: ExprKind::Block(b),
                    span: sp,
                }
            };
            end = eb.span;
            Some(Box::new(eb))
        } else {
            None
        };
        Expr {
            kind: ExprKind::If {
                cond: Box::new(cond),
                then_branch,
                else_branch,
            },
            span: start.merge(end),
        }
    }

    fn parse_match(&mut self) -> Expr {
        let start = self.expect(&TokenKind::Match, "`match`");
        let scrutinee = self.parse_expr(false);
        self.expect(&TokenKind::LBrace, "`{`");
        let mut arms = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let a_start = self.peek().span;
            let pat = self.parse_pattern();
            let guard = if self.eat(&TokenKind::If) {
                Some(self.parse_expr(true))
            } else {
                None
            };
            self.expect(&TokenKind::FatArrow, "`=>`");
            let body = self.parse_expr(true);
            let a_end = body.span;
            let _ = self.eat(&TokenKind::Comma);
            arms.push(MatchArm {
                pat,
                guard,
                body,
                span: a_start.merge(a_end),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "`}`");
        Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: start.merge(end),
        }
    }

    fn parse_loop(&mut self, label: Option<String>) -> Expr {
        let start = self.expect(&TokenKind::Loop, "`loop`");
        let body = self.parse_block();
        let end = body.span;
        Expr {
            kind: ExprKind::Loop { label, body },
            span: start.merge(end),
        }
    }

    fn parse_while(&mut self, label: Option<String>) -> Expr {
        let start = self.expect(&TokenKind::While, "`while`");
        if self.eat(&TokenKind::Let) {
            let pat = self.parse_pattern();
            self.expect(&TokenKind::Eq, "`=`");
            let expr = self.parse_expr(false);
            let body = self.parse_block();
            let end = body.span;
            return Expr {
                kind: ExprKind::WhileLet {
                    label,
                    pat,
                    expr: Box::new(expr),
                    body,
                },
                span: start.merge(end),
            };
        }
        let cond = self.parse_expr(false);
        let body = self.parse_block();
        let end = body.span;
        Expr {
            kind: ExprKind::While {
                label,
                cond: Box::new(cond),
                body,
            },
            span: start.merge(end),
        }
    }

    fn parse_for(&mut self, label: Option<String>) -> Expr {
        let start = self.expect(&TokenKind::For, "`for`");
        let pat = self.parse_pattern();
        self.expect(&TokenKind::In, "`in`");
        let iter = self.parse_expr(false);
        let body = self.parse_block();
        let end = body.span;
        Expr {
            kind: ExprKind::For {
                label,
                pat,
                iter: Box::new(iter),
                body,
            },
            span: start.merge(end),
        }
    }
}

fn is_block_like_expr(kind: &ExprKind) -> bool {
    matches!(
        kind,
        ExprKind::Block(_)
            | ExprKind::If { .. }
            | ExprKind::IfLet { .. }
            | ExprKind::Match { .. }
            | ExprKind::Loop { .. }
            | ExprKind::While { .. }
            | ExprKind::WhileLet { .. }
            | ExprKind::For { .. }
    )
}

fn can_start_expr(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Int(_, _)
            | TokenKind::Float(_, _)
            | TokenKind::Str(_)
            | TokenKind::Char(_)
            | TokenKind::True
            | TokenKind::False
            | TokenKind::Ident(_)
            | TokenKind::SelfLower
            | TokenKind::SelfUpper
            | TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::LBrace
            | TokenKind::If
            | TokenKind::Match
            | TokenKind::Loop
            | TokenKind::While
            | TokenKind::For
            | TokenKind::Minus
            | TokenKind::Bang
            | TokenKind::Amp
            | TokenKind::Star
            | TokenKind::Pipe
            | TokenKind::PipePipe
            | TokenKind::DotDot
            | TokenKind::DotDotEq
            | TokenKind::Return
            | TokenKind::Break
            | TokenKind::Continue
            | TokenKind::Lifetime(_)
    )
}

fn peek_bin_op(kind: &TokenKind) -> Option<(BinOp, u8)> {
    match kind {
        TokenKind::PipePipe => Some((BinOp::Or, 1)),
        TokenKind::AmpAmp => Some((BinOp::And, 2)),
        TokenKind::EqEq => Some((BinOp::Eq, 3)),
        TokenKind::NotEq => Some((BinOp::NotEq, 3)),
        TokenKind::Lt => Some((BinOp::Lt, 3)),
        TokenKind::LtEq => Some((BinOp::LtEq, 3)),
        TokenKind::Gt => Some((BinOp::Gt, 3)),
        TokenKind::GtEq => Some((BinOp::GtEq, 3)),
        TokenKind::Pipe => Some((BinOp::BitOr, 4)),
        TokenKind::Caret => Some((BinOp::BitXor, 5)),
        TokenKind::Amp => Some((BinOp::BitAnd, 6)),
        TokenKind::Shl => Some((BinOp::Shl, 7)),
        TokenKind::Shr => Some((BinOp::Shr, 7)),
        TokenKind::Plus => Some((BinOp::Add, 8)),
        TokenKind::Minus => Some((BinOp::Sub, 8)),
        TokenKind::Star => Some((BinOp::Mul, 9)),
        TokenKind::Slash => Some((BinOp::Div, 9)),
        TokenKind::Percent => Some((BinOp::Rem, 9)),
        _ => None,
    }
}
