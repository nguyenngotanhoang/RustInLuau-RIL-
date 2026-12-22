use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::ast::{SelfKind, VariantKind};
use crate::span::Span;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    I8,
    I16,
    I32,
    I64,
    ISize,
    U8,
    U16,
    U32,
    U64,
    USize,
    F32,
    F64,
    Bool,
    Char,
    Str,
    Unit,
    Never,

    Tuple(Vec<Type>),
    Array(Box<Type>, usize),
    Vec(Box<Type>),
    BufferVec(Box<Type>),
    HashMap(Box<Type>, Box<Type>),
    Option(Box<Type>),
    Result(Box<Type>, Box<Type>),
    Range(Box<Type>),
    Iterator(Box<Type>),
    Future(Box<Type>),
    TaskHandle(Box<Type>),

    Ref {
        is_mut: bool,
        inner: Box<Type>,
    },
    Fn {
        params: Vec<Type>,
        ret: Box<Type>,
    },

    Struct(String, Vec<Type>),
    Enum(String, Vec<Type>),
    Extern(String),
    Generic(String),

    /// Unconstrained integer / float literal before coercion
    IntVar,
    FloatVar,
    Unknown,
    Error,
}

impl Type {
    pub fn is_int(&self) -> bool {
        matches!(
            self,
            Type::I8
                | Type::I16
                | Type::I32
                | Type::I64
                | Type::ISize
                | Type::U8
                | Type::U16
                | Type::U32
                | Type::U64
                | Type::USize
                | Type::IntVar
        )
    }

    pub fn is_unsigned_int(&self) -> bool {
        matches!(
            self,
            Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::USize
        )
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Type::F32 | Type::F64 | Type::FloatVar)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_int() || self.is_float()
    }

    pub fn deref_all(&self) -> &Type {
        match self {
            Type::Ref { inner, .. } => inner.deref_all(),
            other => other,
        }
    }

    pub fn concrete_default(&self) -> Type {
        match self {
            Type::IntVar => Type::I32,
            Type::FloatVar => Type::F64,
            Type::Tuple(ts) => Type::Tuple(ts.iter().map(|t| t.concrete_default()).collect()),
            Type::Array(e, n) => Type::Array(Box::new(e.concrete_default()), *n),
            Type::Vec(e) => Type::Vec(Box::new(e.concrete_default())),
            Type::BufferVec(e) => Type::BufferVec(Box::new(e.concrete_default())),
            Type::HashMap(k, v) => {
                Type::HashMap(Box::new(k.concrete_default()), Box::new(v.concrete_default()))
            }
            Type::Option(i) => Type::Option(Box::new(i.concrete_default())),
            Type::Result(o, e) => {
                Type::Result(Box::new(o.concrete_default()), Box::new(e.concrete_default()))
            }
            Type::Range(i) => Type::Range(Box::new(i.concrete_default())),
            Type::Iterator(i) => Type::Iterator(Box::new(i.concrete_default())),
            Type::Future(i) => Type::Future(Box::new(i.concrete_default())),
            Type::TaskHandle(i) => Type::TaskHandle(Box::new(i.concrete_default())),
            Type::Ref { is_mut, inner } => Type::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.concrete_default()),
            },
            Type::Struct(n, args) => {
                Type::Struct(n.clone(), args.iter().map(|t| t.concrete_default()).collect())
            }
            Type::Enum(n, args) => {
                Type::Enum(n.clone(), args.iter().map(|t| t.concrete_default()).collect())
            }
            other => other.clone(),
        }
    }

    pub fn substitute(&self, map: &HashMap<String, Type>) -> Type {
        match self {
            Type::Generic(name) => map.get(name).cloned().unwrap_or_else(|| self.clone()),
            Type::Tuple(ts) => Type::Tuple(ts.iter().map(|t| t.substitute(map)).collect()),
            Type::Array(e, n) => Type::Array(Box::new(e.substitute(map)), *n),
            Type::Vec(e) => Type::Vec(Box::new(e.substitute(map))),
            Type::BufferVec(e) => Type::BufferVec(Box::new(e.substitute(map))),
            Type::HashMap(k, v) => {
                Type::HashMap(Box::new(k.substitute(map)), Box::new(v.substitute(map)))
            }
            Type::Option(i) => Type::Option(Box::new(i.substitute(map))),
            Type::Result(o, e) => {
                Type::Result(Box::new(o.substitute(map)), Box::new(e.substitute(map)))
            }
            Type::Range(i) => Type::Range(Box::new(i.substitute(map))),
            Type::Iterator(i) => Type::Iterator(Box::new(i.substitute(map))),
            Type::Future(i) => Type::Future(Box::new(i.substitute(map))),
            Type::TaskHandle(i) => Type::TaskHandle(Box::new(i.substitute(map))),
            Type::Ref { is_mut, inner } => Type::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.substitute(map)),
            },
            Type::Fn { params, ret } => Type::Fn {
                params: params.iter().map(|p| p.substitute(map)).collect(),
                ret: Box::new(ret.substitute(map)),
            },
            Type::Struct(n, args) => {
                Type::Struct(n.clone(), args.iter().map(|a| a.substitute(map)).collect())
            }
            Type::Enum(n, args) => {
                Type::Enum(n.clone(), args.iter().map(|a| a.substitute(map)).collect())
            }
            other => other.clone(),
        }
    }

    pub fn mangle(&self) -> String {
        match self.concrete_default() {
            Type::I8 => "i8".into(),
            Type::I16 => "i16".into(),
            Type::I32 => "i32".into(),
            Type::I64 => "i64".into(),
            Type::ISize => "isize".into(),
            Type::U8 => "u8".into(),
            Type::U16 => "u16".into(),
            Type::U32 => "u32".into(),
            Type::U64 => "u64".into(),
            Type::USize => "usize".into(),
            Type::F32 => "f32".into(),
            Type::F64 => "f64".into(),
            Type::Bool => "bool".into(),
            Type::Char => "char".into(),
            Type::Str => "String".into(),
            Type::Unit => "unit".into(),
            Type::Never => "never".into(),
            Type::Tuple(ts) => {
                let inner: Vec<String> = ts.iter().map(|t| t.mangle()).collect();
                format!("tup_{}", inner.join("_"))
            }
            Type::Array(e, n) => format!("arr_{}_{}", e.mangle(), n),
            Type::Vec(e) => format!("Vec_{}", e.mangle()),
            Type::BufferVec(e) => format!("BufVec_{}", e.mangle()),
            Type::HashMap(k, v) => format!("Map_{}_{}", k.mangle(), v.mangle()),
            Type::Option(i) => format!("Opt_{}", i.mangle()),
            Type::Result(o, e) => format!("Res_{}_{}", o.mangle(), e.mangle()),
            Type::Ref { inner, .. } => inner.mangle(),
            Type::Struct(n, args) | Type::Enum(n, args) => {
                if args.is_empty() {
                    n
                } else {
                    let a: Vec<String> = args.iter().map(|t| t.mangle()).collect();
                    format!("{}_{}", n, a.join("_"))
                }
            }
            Type::Extern(n) => n,
            Type::Generic(n) => n,
            _ => "any".into(),
        }
    }

    pub fn is_copy(&self, copy_types: &HashSet<String>) -> bool {
        match self {
            Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::ISize
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::USize
            | Type::F32
            | Type::F64
            | Type::Bool
            | Type::Char
            | Type::Unit
            | Type::Never
            | Type::IntVar
            | Type::FloatVar
            | Type::Unknown
            | Type::Error => true,
            Type::Ref { is_mut: false, .. } => true,
            Type::Ref { is_mut: true, .. } => false,
            Type::Fn { .. } => true,
            Type::Range(inner) => inner.is_copy(copy_types),
            Type::Tuple(elems) => elems.iter().all(|e| e.is_copy(copy_types)),
            Type::Array(elem, _) => elem.is_copy(copy_types),
            Type::Option(inner) => inner.is_copy(copy_types),
            Type::Result(ok, err) => ok.is_copy(copy_types) && err.is_copy(copy_types),
            Type::Struct(name, _) | Type::Enum(name, _) => copy_types.contains(name),
            Type::Extern(name) => matches!(
                name.as_str(),
                "Vector2" | "Vector3" | "CFrame" | "Color3" | "UDim" | "UDim2" | "TweenInfo" | "EnumItem"
            ),
            Type::Str
            | Type::Vec(_)
            | Type::BufferVec(_)
            | Type::HashMap(_, _)
            | Type::Iterator(_)
            | Type::Future(_)
            | Type::TaskHandle(_)
            | Type::Generic(_) => false,
        }
    }

    pub fn to_luau_type(&self, packed_structs: &HashMap<String, PackedLayout>) -> String {
        match self.concrete_default() {
            Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::ISize
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::USize
            | Type::F32
            | Type::F64 => "number".into(),
            Type::Bool => "boolean".into(),
            Type::Char | Type::Str => "string".into(),
            Type::Unit | Type::Never => "()".into(),
            Type::Tuple(ts) => {
                if ts.is_empty() {
                    "()".into()
                } else {
                    let fields: Vec<String> = ts
                        .iter()
                        .enumerate()
                        .map(|(i, t)| format!("_{}: {}", i, t.to_luau_type(packed_structs)))
                        .collect();
                    format!("{{ {} }}", fields.join(", "))
                }
            }
            Type::Array(e, _) | Type::Vec(e) => format!("{{ {} }}", e.to_luau_type(packed_structs)),
            Type::BufferVec(_) => "BufferVec".into(),
            Type::HashMap(k, v) => format!(
                "{{ [{}]: {} }}",
                k.to_luau_type(packed_structs),
                v.to_luau_type(packed_structs)
            ),
            Type::Option(i) => format!("Option<{}>", i.to_luau_type(packed_structs)),
            Type::Result(o, e) => format!(
                "Result<{}, {}>",
                o.to_luau_type(packed_structs),
                e.to_luau_type(packed_structs)
            ),
            Type::Range(_) => "{ start: number, stop: number, inclusive: boolean }".into(),
            Type::Iterator(e) => format!("{{ {} }}", e.to_luau_type(packed_structs)),
            Type::Future(inner) => inner.to_luau_type(packed_structs),
            Type::TaskHandle(inner) => format!("TaskHandle<{}>", inner.to_luau_type(packed_structs)),
            Type::Ref { inner, .. } => inner.to_luau_type(packed_structs),
            Type::Fn { params, ret } => {
                let ps: Vec<String> = params
                    .iter()
                    .map(|p| p.to_luau_type(packed_structs))
                    .collect();
                let r = if matches!(*ret, Type::Unit) {
                    "()".to_string()
                } else {
                    ret.to_luau_type(packed_structs)
                };
                format!("({}) -> {}", ps.join(", "), r)
            }
            Type::Struct(name, args) => {
                if packed_structs.contains_key(&name) {
                    "buffer".into()
                } else if args.is_empty() {
                    name
                } else {
                    let a: Vec<String> = args
                        .iter()
                        .map(|t| t.to_luau_type(packed_structs))
                        .collect();
                    format!("{}<{}>", name, a.join(", "))
                }
            }
            Type::Enum(name, args) => {
                if args.is_empty() {
                    name
                } else {
                    let a: Vec<String> = args
                        .iter()
                        .map(|t| t.to_luau_type(packed_structs))
                        .collect();
                    format!("{}<{}>", name, a.join(", "))
                }
            }
            Type::Extern(_) | Type::Generic(_) | Type::Unknown | Type::Error | Type::IntVar | Type::FloatVar => {
                "any".into()
            }
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::I8 => write!(f, "i8"),
            Type::I16 => write!(f, "i16"),
            Type::I32 => write!(f, "i32"),
            Type::I64 => write!(f, "i64"),
            Type::ISize => write!(f, "isize"),
            Type::U8 => write!(f, "u8"),
            Type::U16 => write!(f, "u16"),
            Type::U32 => write!(f, "u32"),
            Type::U64 => write!(f, "u64"),
            Type::USize => write!(f, "usize"),
            Type::F32 => write!(f, "f32"),
            Type::F64 => write!(f, "f64"),
            Type::Bool => write!(f, "bool"),
            Type::Char => write!(f, "char"),
            Type::Str => write!(f, "String"),
            Type::Unit => write!(f, "()"),
            Type::Never => write!(f, "!"),
            Type::Tuple(ts) => {
                write!(f, "(")?;
                for (i, t) in ts.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", t)?;
                }
                write!(f, ")")
            }
            Type::Array(e, n) => write!(f, "[{}; {}]", e, n),
            Type::Vec(e) => write!(f, "Vec<{}>", e),
            Type::BufferVec(e) => write!(f, "BufferVec<{}>", e),
            Type::HashMap(k, v) => write!(f, "HashMap<{}, {}>", k, v),
            Type::Option(i) => write!(f, "Option<{}>", i),
            Type::Result(o, e) => write!(f, "Result<{}, {}>", o, e),
            Type::Range(i) => write!(f, "Range<{}>", i),
            Type::Iterator(i) => write!(f, "Iterator<{}>", i),
            Type::Future(i) => write!(f, "Future<{}>", i),
            Type::TaskHandle(i) => write!(f, "TaskHandle<{}>", i),
            Type::Ref { is_mut: true, inner } => write!(f, "&mut {}", inner),
            Type::Ref { is_mut: false, inner } => write!(f, "&{}", inner),
            Type::Fn { params, ret } => {
                write!(f, "fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", p)?;
                }
                write!(f, ") -> {}", ret)
            }
            Type::Struct(n, args) | Type::Enum(n, args) => {
                write!(f, "{}", n)?;
                if !args.is_empty() {
                    write!(f, "<")?;
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{}", a)?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            Type::Extern(n) | Type::Generic(n) => write!(f, "{}", n),
            Type::IntVar => write!(f, "{{integer}}"),
            Type::FloatVar => write!(f, "{{float}}"),
            Type::Unknown => write!(f, "_"),
            Type::Error => write!(f, "{{error}}"),
        }
    }
}

/// Memory layout for `#[packed]` structs stored directly inside Luau `buffer` objects!
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackedPrim {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    F32,
    F64,
    Bool,
}

impl PackedPrim {
    pub fn from_type(ty: &Type) -> Option<Self> {
        match ty {
            Type::U8 => Some(Self::U8),
            Type::I8 => Some(Self::I8),
            Type::U16 => Some(Self::U16),
            Type::I16 => Some(Self::I16),
            Type::U32 | Type::USize => Some(Self::U32),
            Type::I32 | Type::ISize => Some(Self::I32),
            Type::F32 => Some(Self::F32),
            Type::F64 | Type::I64 | Type::U64 => Some(Self::F64),
            Type::Bool => Some(Self::Bool),
            _ => None,
        }
    }

    pub fn size_align(&self) -> (usize, usize) {
        match self {
            Self::U8 | Self::I8 | Self::Bool => (1, 1),
            Self::U16 | Self::I16 => (2, 2),
            Self::U32 | Self::I32 | Self::F32 => (4, 4),
            Self::F64 => (8, 8),
        }
    }

    pub fn luau_read_fn(&self) -> &'static str {
        match self {
            Self::U8 | Self::Bool => "buffer.readu8",
            Self::I8 => "buffer.readi8",
            Self::U16 => "buffer.readu16",
            Self::I16 => "buffer.readi16",
            Self::U32 => "buffer.readu32",
            Self::I32 => "buffer.readi32",
            Self::F32 => "buffer.readf32",
            Self::F64 => "buffer.readf64",
        }
    }

    pub fn luau_write_fn(&self) -> &'static str {
        match self {
            Self::U8 | Self::Bool => "buffer.writeu8",
            Self::I8 => "buffer.writei8",
            Self::U16 => "buffer.writeu16",
            Self::I16 => "buffer.writei16",
            Self::U32 => "buffer.writeu32",
            Self::I32 => "buffer.writei32",
            Self::F32 => "buffer.writef32",
            Self::F64 => "buffer.writef64",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PackedField {
    pub name: String,
    pub offset: usize,
    pub prim: PackedPrim,
}

#[derive(Debug, Clone)]
pub struct PackedLayout {
    pub fields: Vec<PackedField>,
    pub stride: usize,
    pub align: usize,
}

impl PackedLayout {
    pub fn field(&self, name: &str) -> Option<&PackedField> {
        self.fields.iter().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone)]
pub struct StructInfo {
    pub name: String,
    pub generics: Vec<String>,
    pub is_tuple: bool,
    pub is_unit: bool,
    pub is_packed: bool,
    pub fields: Vec<(String, Type)>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariantInfo {
    pub name: String,
    pub kind_tag: VariantShape,
    pub fields: Vec<(String, Type)>, // For tuple: "_0", "_1", ...
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantShape {
    Unit,
    Tuple,
    Struct,
}

impl From<&VariantKind> for VariantShape {
    fn from(k: &VariantKind) -> Self {
        match k {
            VariantKind::Unit => VariantShape::Unit,
            VariantKind::Tuple(_) => VariantShape::Tuple,
            VariantKind::Struct(_) => VariantShape::Struct,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub name: String,
    pub generics: Vec<String>,
    pub variants: Vec<EnumVariantInfo>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub name: String,
    pub generics: Vec<(String, Vec<String>)>, // (param_name, trait_bounds)
    pub params: Vec<(String, Type, Option<SelfKind>)>,
    pub ret: Type,
    pub is_async: bool,
    pub is_extern: bool,
    pub luau_global: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TraitInfo {
    pub name: String,
    pub methods: HashMap<String, FnSig>,
    pub required_methods: HashSet<String>,
}

/// Complete resolved type information passed from typecheck -> borrowcheck -> optimize -> codegen.
#[derive(Debug, Default, Clone)]
pub struct TypeTable {
    pub structs: HashMap<String, StructInfo>,
    pub enums: HashMap<String, EnumInfo>,
    pub traits: HashMap<String, TraitInfo>,
    pub type_aliases: HashMap<String, Type>,
    pub extern_types: HashMap<String, HashMap<String, FnSig>>,
    pub extern_statics: HashMap<String, (Type, String)>, // name -> (ty, luau_global)
    pub functions: HashMap<String, FnSig>,
    pub methods: HashMap<(String, String), FnSig>, // (type_name, method_name) -> sig
    pub trait_impls: HashMap<(String, String), Vec<String>>, // (type_name, trait_name) -> methods
    pub consts: HashMap<String, Type>,
    pub(crate) const_refs: HashSet<Span>,
    pub copy_types: HashSet<String>,
    pub drop_types: HashSet<String>,
    pub packed_layouts: HashMap<String, PackedLayout>,

    /// Resolved expression types indexed by span
    pub expr_types: HashMap<Span, Type>,
    /// Resolved call instantiations for generic functions: span -> (fn_name, concrete type args)
    pub generic_calls: HashMap<Span, (String, Vec<Type>)>,
    /// Resolved method dispatch: span -> (target_type_name, method_name, is_extern_colon_call)
    pub method_resolutions: HashMap<Span, MethodResolution>,
}

#[derive(Debug, Clone)]
pub struct MethodResolution {
    pub owner: String,
    pub method: String,
    pub is_extern_method: bool,
    pub is_builtin: bool,
    pub self_kind: Option<SelfKind>,
}
