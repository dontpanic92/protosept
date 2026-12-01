use std::{
    collections::{BTreeMap, HashMap},
    fmt::Debug,
};

use crate::intern::InternedString;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Constant {
    Integer(i64),
    Float(f64),
    String(InternedString),
    Boolean(bool),
}

/// Unique identifier for functions in the symbol table
pub type FunctionId = u32;

/// Unique identifier for types (Struct, Enum, Proto) in the symbol table
pub type TypeId = u32;

/// Unique identifier for symbols in the symbol table
pub type SymbolId = u32;

/// Unique identifier for modules in the symbol table
pub type ModuleId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReturnKind {
    /// Method returns a single non-nullable value (or a struct/proto/box).
    Value,
    /// Method returns `?T` (nullable).
    Optional,
    /// Method returns `unit` / has no `-> ...` clause.
    Void,
}

/// Structural descriptor of an `@foreign` proto method's declared return
/// type. The host dispatcher uses this to decide how to marshal the
/// return value back from a C-ABI virtual call without consulting the
/// AST. `Foreign` carries the type_tag of the returned interface so the
/// dispatcher can `register_foreign_type`/`push_foreign` the result.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HostReturnTy {
    Void,
    Int,
    Float,
    Bool,
    String,
    Foreign { type_tag: InternedString },
    Optional(Box<HostReturnTy>),
    Array(Box<HostReturnTy>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum SymbolKind {
    Constant(Constant),
    Function {
        func_id: FunctionId,
        address: u32,
    },
    Type(TypeId), // Unified for Struct, Enum, Proto
    Module(ModuleId),
    /// A method dispatched by a host function (registered via
    /// `Context::register_foreign_type`). `CallProtoMethod` resolves to one
    /// of these via the synthetic carrier struct's vtable entry.
    ///
    /// At dispatch time the runtime pushes (top → bottom)
    /// `type_tag, method_name, vtable_slot, return_ty` onto the stack and
    /// invokes `dispatcher` via the existing `InvokeHost` opcode. The
    /// host dispatcher reads its own arguments off the runtime stack
    /// based on the `Data` shapes of the popped values plus the
    /// `(vtable_slot, return_ty)` pair pushed here.
    HostMethod {
        dispatcher_name: InternedString,
        method_name: InternedString,
        type_tag: InternedString,
        param_count: u32, // includes self
        return_kind: ReturnKind,
        /// Index of this method within its `@foreign` proto, in
        /// declaration order. The host dispatcher converts this to a
        /// COM vtable slot by adding the IUnknown prefix length (3).
        vtable_slot: u32,
        /// Structural return-type descriptor used by the host dispatcher
        /// to marshal the C-ABI return value back into a protosept
        /// `Data`. Null for non-foreign HostMethod symbols (rare; reserved).
        return_ty: HostReturnTy,
    },
}

impl SymbolKind {
    pub fn discriminant(&self) -> std::mem::Discriminant<SymbolKind> {
        std::mem::discriminant(self)
    }

    pub fn discriminant_of_function() -> std::mem::Discriminant<SymbolKind> {
        std::mem::discriminant(&SymbolKind::Function {
            func_id: 0,
            address: 0,
        })
    }

    pub fn discriminant_of_type() -> std::mem::Discriminant<SymbolKind> {
        std::mem::discriminant(&SymbolKind::Type(0))
    }

    // Deprecated: use discriminant_of_type() instead
    // Kept for backward compatibility during refactoring
    pub fn discriminant_of_struct() -> std::mem::Discriminant<SymbolKind> {
        std::mem::discriminant(&SymbolKind::Type(0))
    }

    pub fn discriminant_of_enum() -> std::mem::Discriminant<SymbolKind> {
        std::mem::discriminant(&SymbolKind::Type(0))
    }

    pub fn discriminant_of_proto() -> std::mem::Discriminant<SymbolKind> {
        std::mem::discriminant(&SymbolKind::Type(0))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Symbol {
    pub name: InternedString,
    pub qualified_name: InternedString,
    pub kind: SymbolKind,
    pub children: BTreeMap<InternedString, SymbolId>,
}

impl Symbol {
    pub fn new(name: InternedString, qualified_name: InternedString, kind: SymbolKind) -> Self {
        Symbol {
            name,
            qualified_name,
            kind,
            children: BTreeMap::new(),
        }
    }

    pub fn get_function_address(&self) -> Option<u32> {
        match &self.kind {
            SymbolKind::Function { address, .. } => Some(*address),
            _ => None,
        }
    }

    pub fn get_func_id(&self) -> Option<FunctionId> {
        match &self.kind {
            SymbolKind::Function { func_id, .. } => Some(*func_id),
            _ => None,
        }
    }

    pub fn get_type_id(&self) -> Option<TypeId> {
        match &self.kind {
            SymbolKind::Type(type_id) => Some(*type_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Function {
    pub qualified_name: InternedString,
    #[serde(default)]
    pub is_pub: bool,
    #[serde(default)]
    pub is_associated_value: bool,
    pub params: Vec<Type>,
    pub param_names: Vec<InternedString>,
    #[serde(skip)]
    pub param_defaults: Vec<Option<crate::ast::Expression>>,
    /// Root-scope name of the synthetic zero-argument thunk that evaluates each
    /// parameter's default, parallel to `params`. The thunk is compiled in the
    /// module that *declares* the default, so a call site in another module can
    /// reach it with `CallExternal` instead of re-generating the defining
    /// module's AST in its own scope (see `specs/language-gaps.md` #25).
    /// Unlike `param_defaults`, this survives serialization.
    #[serde(default)]
    pub param_default_thunks: Vec<Option<InternedString>>,
    pub return_type: Type,
    #[serde(skip)]
    pub attributes: Vec<crate::ast::Attribute>,
    // Intrinsic name if this is an intrinsic function (e.g., "box_new" for box() constructor)
    // Extracted from @intrinsic("name") attribute for special compiler-recognized functions
    pub intrinsic_name: Option<InternedString>,
    // For generic functions: stores the original type parameter names
    pub type_parameters: Vec<InternedString>,
    // For generic functions: stores proto bounds per type parameter (parallel to type_parameters)
    pub type_param_bounds: Vec<Vec<InternedString>>,
    // For generic functions: stores the original parsed parameter types (before substitution)
    #[serde(skip)]
    pub generic_param_types: Option<Vec<crate::ast::Type>>,
    // For generic functions: stores the original parsed return type (before substitution)
    #[serde(skip)]
    pub generic_return_type: Option<crate::ast::Type>,
    // For generic functions: stores the function body AST for monomorphization
    #[serde(skip)]
    pub generic_body: Option<Vec<crate::ast::Statement>>,
    // For monomorphized functions: stores the base generic function's FunctionId and concrete type arguments
    pub monomorphization: Option<(FunctionId, Vec<Type>)>,
}

impl Function {
    /// `param_default_thunks` re-aligned to `params` and with the first `skip`
    /// entries dropped (used to strip a `self` receiver). The stored vector is
    /// only grown up to the last defaulted parameter, so it may be shorter than
    /// `params` — or empty — and must not be sliced directly.
    pub fn default_thunks_skipping(&self, skip: usize) -> Vec<Option<InternedString>> {
        (skip..self.params.len())
            .map(|i| self.param_default_thunks.get(i).cloned().flatten())
            .collect()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Enum {
    pub qualified_name: InternedString,
    #[serde(default)]
    pub is_pub: bool,
    pub variants: Vec<(InternedString, Vec<Type>)>, // (variant_name, field_types)
    #[serde(skip)]
    pub attributes: Vec<crate::ast::Attribute>,
    // For generic enums: stores the original type parameter names
    pub type_parameters: Vec<InternedString>,
    // For generic enums: stores proto bounds per type parameter (parallel to type_parameters)
    pub type_param_bounds: Vec<Vec<InternedString>>,
    // For generic enums: stores the original parsed variant field types (before substitution)
    #[serde(skip)]
    pub generic_variant_types: Option<Vec<Vec<crate::ast::Type>>>,
    // For monomorphized enums: stores the base generic enum's TypeId and concrete type arguments
    pub monomorphization: Option<(TypeId, Vec<Type>)>,
    // Protocol conformances
    pub conforming_to: Vec<TypeId>,
    // Type args provided per conformance entry (parallel to `conforming_to`).
    // Empty for non-generic protos.
    #[serde(default)]
    pub conforming_to_args: Vec<Vec<Type>>,
    // Associated methods
    pub methods: Vec<FunctionId>,
    // Source module path (set when type is imported from another module)
    pub source_module: Option<InternedString>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Struct {
    pub qualified_name: InternedString,
    #[serde(default)]
    pub is_pub: bool,
    pub fields: Vec<(InternedString, Type)>,
    #[serde(default)]
    pub field_visibility: Vec<bool>,
    #[serde(skip)]
    pub field_defaults: Vec<Option<crate::ast::Expression>>,
    /// Root-scope name of the synthetic zero-argument thunk that evaluates each
    /// field's default, parallel to `fields`. See `Function::param_default_thunks`.
    #[serde(default)]
    pub field_default_thunks: Vec<Option<InternedString>>,
    #[serde(skip)]
    pub attributes: Vec<crate::ast::Attribute>,
    // For generic structs: stores the original type parameter names
    pub type_parameters: Vec<InternedString>,
    // For generic structs: stores proto bounds per type parameter (parallel to type_parameters)
    pub type_param_bounds: Vec<Vec<InternedString>>,
    // For generic structs: stores the original parsed field types (before substitution)
    #[serde(skip)]
    pub generic_field_types: Option<Vec<crate::ast::Type>>,
    // For monomorphized structs: stores the base generic struct's TypeId and concrete type arguments
    pub monomorphization: Option<(TypeId, Vec<Type>)>,
    // Protocol conformances
    pub conforming_to: Vec<TypeId>,
    // Type args provided per conformance entry (parallel to `conforming_to`).
    // Empty for non-generic protos.
    #[serde(default)]
    pub conforming_to_args: Vec<Vec<Type>>,
    // Associated methods
    pub methods: Vec<FunctionId>,
    // Source module path (set when type is imported from another module)
    pub source_module: Option<InternedString>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Proto {
    pub qualified_name: InternedString,
    #[serde(default)]
    pub is_pub: bool,
    /// Direct base protos declared by `proto[Base1, Base2] Derived`.
    #[serde(default)]
    pub bases: Vec<TypeId>,
    pub methods: Vec<(InternedString, Vec<Type>, Option<Type>)>, // (name, params, return_type)
    /// For generic protos: type parameter names (e.g. ["T"] for `proto Iterator<T>`).
    /// Empty for non-generic protos, preserving all existing behaviour.
    #[serde(default)]
    pub type_parameters: Vec<InternedString>,
    /// For generic protos: proto bounds per type parameter (parallel to `type_parameters`).
    #[serde(default)]
    pub type_param_bounds: Vec<Vec<InternedString>>,
    /// For generic protos: method signatures stored as parsed AST `Type`s so that
    /// references to `T`, `Iter`, etc. can be substituted at each use-site.
    /// Always populated alongside `methods` (which holds the eagerly-resolved
    /// form for the zero-type-param fast path).
    #[serde(skip)]
    pub method_templates: Vec<(
        InternedString,
        Vec<crate::ast::Type>,
        Option<crate::ast::Type>,
    )>,
    #[serde(skip)]
    pub attributes: Vec<crate::ast::Attribute>,
    /// `@foreign(type_tag="...")` value, when this proto carries the
    /// `@foreign` attribute. Used by foreign-aware codegen to encode
    /// referenced foreign return types in `HostReturnTy::Foreign`
    /// without re-walking the AST.
    #[serde(default)]
    pub foreign_type_tag: Option<InternedString>,
    /// `@foreign(uuid="...")` value, when present. Surfaced to the host
    /// dispatcher via `Context::foreign_uuid(type_tag)`.
    #[serde(default)]
    pub foreign_uuid: Option<InternedString>,
    /// `@foreign(finalizer="...")` value, when present. Used by the
    /// runtime to register the foreign cell's drop hook during module load.
    #[serde(default)]
    pub foreign_finalizer: Option<InternedString>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PrimitiveType {
    Int,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Float,
    Bool,
    Char,
    String,
    Unit,
}

impl PrimitiveType {
    pub fn is_fixed_integer(self) -> bool {
        matches!(
            self,
            Self::I8
                | Self::U8
                | Self::I16
                | Self::U16
                | Self::I32
                | Self::U32
                | Self::I64
                | Self::U64
        )
    }

    pub fn is_integer(self) -> bool {
        self == Self::Int || self.is_fixed_integer()
    }

    pub fn integer_bounds(self) -> Option<(i64, i64)> {
        match self {
            Self::Int | Self::I64 => Some((i64::MIN, i64::MAX)),
            Self::I8 => Some((i8::MIN as i64, i8::MAX as i64)),
            Self::U8 => Some((0, u8::MAX as i64)),
            Self::I16 => Some((i16::MIN as i64, i16::MAX as i64)),
            Self::U16 => Some((0, u16::MAX as i64)),
            Self::I32 => Some((i32::MIN as i64, i32::MAX as i64)),
            Self::U32 => Some((0, u32::MAX as i64)),
            // u64 is intentionally capped at i64::MAX while Data::Int is the runtime carrier.
            Self::U64 => Some((0, i64::MAX)),
            _ => None,
        }
    }

    pub fn is_unsigned_integer(self) -> bool {
        matches!(self, Self::U8 | Self::U16 | Self::U32 | Self::U64)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::I8 => "i8",
            Self::U8 => "u8",
            Self::I16 => "i16",
            Self::U16 => "u16",
            Self::I32 => "i32",
            Self::U32 => "u32",
            Self::I64 => "i64",
            Self::U64 => "u64",
            Self::Float => "float",
            Self::Bool => "bool",
            Self::Char => "char",
            Self::String => "string",
            Self::Unit => "unit",
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum Type {
    Primitive(PrimitiveType),
    Reference(Box<Type>),
    RefMut(Box<Type>),
    Array(Box<Type>),
    BoxType(Box<Type>),
    /// Persistent, non-owning foreign handle (`handle<T>`). Distinct from
    /// `BoxType` because it never owns the host object and must never run
    /// a finalizer when collected — it only tracks the identity of a
    /// host-owned value via `Data::Foreign::handle_generation`. Restricted
    /// in practice to foreign proto types returned from/accepted by
    /// `@intrinsic` native functions (see `p7/src/native_abi.rs`
    /// `make_foreign_handle`/`invalidate_foreign_handle`).
    HandleType(Box<Type>),
    Enum(TypeId),
    Struct(TypeId),
    Proto(TypeId),
    /// Generic proto instantiation `P<args...>`. Used in type expressions
    /// like `box<Iterator<int>>` and on the struct/enum side via
    /// `conforming_to_args`. Runtime dispatch (`CallProtoMethod`) keys off
    /// the base `TypeId` and method-name hash, so this variant has no
    /// runtime cost — it only exists during type checking.
    ProtoGeneric {
        base: TypeId,
        args: Vec<Type>,
    },
    Nullable(Box<Type>),
    /// Function type: fn(T1, T2) -> R
    Function {
        params: Vec<Type>,
        return_type: Box<Type>,
    },
    /// Tuple type: (T1, T2, ..., Tn) where n >= 2
    Tuple(Vec<Type>),
    /// Map type: HashMap<K, V>
    Map(Box<Type>, Box<Type>),
    /// Retainable shared mutable location. Appended for serialized type compatibility.
    RetainedReference(Box<Type>),
}

impl Type {
    pub fn is_struct(&self) -> bool {
        matches!(self, Type::Struct(_))
    }

    /// Referent type of a borrowed or retained reference, if any.
    pub fn referent(&self) -> Option<&Type> {
        match self {
            Type::Reference(inner) | Type::RefMut(inner) | Type::RetainedReference(inner) => {
                Some(inner)
            }
            _ => None,
        }
    }

    /// True for any borrowed view (`ref<T>` or `refmut<T>`).
    pub fn is_ref(&self) -> bool {
        matches!(self, Type::Reference(_) | Type::RefMut(_))
    }

    /// True only for a mutable borrowed view (`refmut<T>`).
    pub fn is_mut_ref(&self) -> bool {
        matches!(self, Type::RefMut(_))
    }

    /// Check if this type is "copy-treated" according to the spec (§6.3):
    /// - Primitives (int, float, bool, char, string, unit) are copy-treated
    /// - ref<T> is copy-treated (view/handle copy)
    /// - box<T> is copy-treated (handle copy)
    /// - handle<T> is copy-treated (persistent non-owning handle copy)
    /// - User-defined structs/enums are copy-treated ONLY if they conform to Copy proto
    pub fn is_copy_treated(&self, symbol_table: &SymbolTable) -> bool {
        match self {
            // All primitives are copy-treated by default
            Type::Primitive(_) => true,
            // ref<T>, refmut<T>, box<T> and handle<T> are copy-treated (handle/view copy)
            Type::Reference(_)
            | Type::RefMut(_)
            | Type::RetainedReference(_)
            | Type::BoxType(_)
            | Type::HandleType(_) => true,
            // ?T is copy-treated iff T is copy-treated
            Type::Nullable(inner) => inner.is_copy_treated(symbol_table),
            // User-defined structs: check for Copy proto conformance
            Type::Struct(type_id) => {
                if let TypeDefinition::Struct(s) = symbol_table.get_type(*type_id) {
                    // Check if struct conforms to Copy proto
                    s.conforming_to.iter().any(|proto_id| {
                        if let Some(TypeDefinition::Proto(proto)) =
                            symbol_table.types.get(*proto_id as usize)
                        {
                            proto.qualified_name.ends_with(".Copy")
                                || proto.qualified_name == "Copy"
                        } else {
                            false
                        }
                    })
                } else {
                    false
                }
            }
            // User-defined enums: copy if all variant payloads are copy-treated
            Type::Enum(type_id) => {
                if let TypeDefinition::Enum(e) = symbol_table.get_type(*type_id) {
                    // Explicit Copy conformance
                    let has_copy_proto = e.conforming_to.iter().any(|proto_id| {
                        if let Some(TypeDefinition::Proto(proto)) =
                            symbol_table.types.get(*proto_id as usize)
                        {
                            proto.qualified_name.ends_with(".Copy")
                                || proto.qualified_name == "Copy"
                        } else {
                            false
                        }
                    });
                    if has_copy_proto {
                        return true;
                    }
                    // Auto-copy: all variant payloads must be copy-treated
                    e.variants
                        .iter()
                        .all(|(_, fields)| fields.iter().all(|f| f.is_copy_treated(symbol_table)))
                } else {
                    false
                }
            }
            // Arrays, Protos, and Maps: not copy-treated by default in v1
            Type::Array(_) | Type::Proto(_) | Type::ProtoGeneric { .. } | Type::Map(_, _) => false,
            // Function types (closures): copy-treated only if all captures are Copy
            // For now (non-capturing closures), always copy-treated
            Type::Function { .. } => true,
            // Tuple types: copy-treated iff all component types are copy-treated
            Type::Tuple(elements) => elements.iter().all(|t| t.is_copy_treated(symbol_table)),
        }
    }
}

impl Clone for Type {
    fn clone(&self) -> Self {
        match self {
            Type::Primitive(primitive_type) => Type::Primitive(*primitive_type),
            Type::Reference(r) => Type::Reference(r.clone()),
            Type::RefMut(r) => Type::RefMut(r.clone()),
            Type::RetainedReference(r) => Type::RetainedReference(r.clone()),
            Type::Array(a) => Type::Array(a.clone()),
            Type::BoxType(b) => Type::BoxType(b.clone()),
            Type::HandleType(h) => Type::HandleType(h.clone()),
            Type::Enum(e) => Type::Enum(*e),
            Type::Struct(s) => Type::Struct(*s),
            Type::Proto(p) => Type::Proto(*p),
            Type::ProtoGeneric { base, args } => Type::ProtoGeneric {
                base: *base,
                args: args.clone(),
            },
            Type::Nullable(n) => Type::Nullable(n.clone()),
            Type::Function {
                params,
                return_type,
            } => Type::Function {
                params: params.clone(),
                return_type: return_type.clone(),
            },
            Type::Tuple(elements) => Type::Tuple(elements.clone()),
            Type::Map(k, v) => Type::Map(k.clone(), v.clone()),
        }
    }
}

impl PartialEq for Type {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Type::Primitive(a), Type::Primitive(b)) => a == b,
            (Type::Reference(a), Type::Reference(b)) => *a == *b,
            (Type::RefMut(a), Type::RefMut(b)) => *a == *b,
            (Type::RetainedReference(a), Type::RetainedReference(b)) => a == b,
            (Type::Array(a), Type::Array(b)) => *a == *b,
            (Type::BoxType(a), Type::BoxType(b)) => *a == *b,
            (Type::HandleType(a), Type::HandleType(b)) => *a == *b,
            (Type::Enum(a), Type::Enum(b)) => *a == *b,
            (Type::Struct(a), Type::Struct(b)) => *a == *b,
            (Type::Proto(a), Type::Proto(b)) => *a == *b,
            (
                Type::ProtoGeneric { base: ba, args: aa },
                Type::ProtoGeneric { base: bb, args: ab },
            ) => ba == bb && aa == ab,
            (Type::Nullable(a), Type::Nullable(b)) => *a == *b,
            (
                Type::Function {
                    params: pa,
                    return_type: ra,
                },
                Type::Function {
                    params: pb,
                    return_type: rb,
                },
            ) => pa == pb && ra == rb,
            (Type::Tuple(a), Type::Tuple(b)) => a == b,
            (Type::Map(ka, va), Type::Map(kb, vb)) => ka == kb && va == vb,
            _ => false,
        }
    }
}

impl Eq for Type {}

impl std::hash::Hash for Type {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Type::Primitive(p) => p.hash(state),
            Type::Reference(r) => r.hash(state),
            Type::RefMut(r) => r.hash(state),
            Type::RetainedReference(r) => r.hash(state),
            Type::Array(a) => a.hash(state),
            Type::BoxType(b) => b.hash(state),
            Type::HandleType(h) => h.hash(state),
            Type::Enum(e) => e.hash(state),
            Type::Struct(s) => s.hash(state),
            Type::Proto(p) => p.hash(state),
            Type::ProtoGeneric { base, args } => {
                base.hash(state);
                args.hash(state);
            }
            Type::Nullable(n) => n.hash(state),
            Type::Function {
                params,
                return_type,
            } => {
                params.hash(state);
                return_type.hash(state);
            }
            Type::Tuple(elements) => {
                elements.hash(state);
            }
            Type::Map(k, v) => {
                k.hash(state);
                v.hash(state);
            }
        }
    }
}

impl ToString for Type {
    fn to_string(&self) -> String {
        match self {
            Type::Primitive(primitive_type) => match primitive_type {
                PrimitiveType::Int => "int".to_string(),
                PrimitiveType::I8 => "i8".to_string(),
                PrimitiveType::U8 => "u8".to_string(),
                PrimitiveType::I16 => "i16".to_string(),
                PrimitiveType::U16 => "u16".to_string(),
                PrimitiveType::I32 => "i32".to_string(),
                PrimitiveType::U32 => "u32".to_string(),
                PrimitiveType::I64 => "i64".to_string(),
                PrimitiveType::U64 => "u64".to_string(),
                PrimitiveType::Float => "float".to_string(),
                PrimitiveType::Bool => "bool".to_string(),
                PrimitiveType::Char => "char".to_string(),
                PrimitiveType::String => "string".to_string(),
                PrimitiveType::Unit => "unit".to_string(),
            },
            Type::Reference(r) => format!("ref<{}>", r.to_string()),
            Type::RefMut(r) => format!("refmut<{}>", r.to_string()),
            Type::RetainedReference(r) => format!("&{}", r.to_string()),
            Type::Array(a) => format!("[{}]", a.to_string()),
            Type::BoxType(b) => format!("box<{}>", b.to_string()),
            Type::HandleType(h) => format!("handle<{}>", h.to_string()),
            Type::Enum(e) => format!("enum({})", e),
            Type::Struct(s) => format!("struct({})", s),
            Type::Proto(p) => format!("proto({})", p),
            Type::ProtoGeneric { base, args } => {
                let args_str = args
                    .iter()
                    .map(|a| a.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("proto({})<{}>", base, args_str)
            }
            Type::Nullable(n) => format!("?{}", n.to_string()),
            Type::Function {
                params,
                return_type,
            } => {
                let param_strs: Vec<String> = params.iter().map(|p| p.to_string()).collect();
                format!(
                    "fn({}) -> {}",
                    param_strs.join(", "),
                    return_type.to_string()
                )
            }
            Type::Tuple(elements) => {
                let elem_strs: Vec<String> = elements.iter().map(|t| t.to_string()).collect();
                format!("({})", elem_strs.join(", "))
            }
            Type::Map(k, v) => {
                format!("HashMap<{}, {}>", k.to_string(), v.to_string())
            }
        }
    }
}

/// Type definitions (structs, enums, protocols) - does NOT include functions
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypeDefinition {
    Enum(Enum),
    Struct(Struct),
    Proto(Proto),
}

pub struct ModuleInfo {
    pub path: InternedString,
    pub root_symbol_id: SymbolId,
}

pub struct SymbolTable {
    pub symbols: Vec<Symbol>,
    pub functions: Vec<Function>,
    pub types: Vec<TypeDefinition>,

    pub modules: Vec<ModuleInfo>,
    pub module_path_to_id: HashMap<InternedString, ModuleId>,

    pub symbol_chain: Vec<SymbolId>,

    // Cache for monomorphized types: (base_type_id, type_args) -> monomorphized_type_id
    pub monomorphization_cache: HashMap<(TypeId, Vec<Type>), TypeId>,
    // Cache for monomorphized functions: (base_func_id, type_args) -> monomorphized_func_id
    pub function_monomorphization_cache: HashMap<(FunctionId, Vec<Type>), FunctionId>,
}

impl Default for SymbolTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SymbolTable {
    /// Finds the nearest symbol in the current chain that matches the given SymbolKind discriminant.
    pub fn find_nearest_symbol_id_by_kind(
        &self,
        kind: std::mem::Discriminant<SymbolKind>,
    ) -> Option<&SymbolId> {
        for symbol_id in self.symbol_chain.iter().rev() {
            let symbol = &self.symbols[*symbol_id as usize];
            if symbol.kind.discriminant() == kind {
                return Some(symbol_id);
            }
        }
        None
    }

    pub fn new() -> Self {
        let root = Symbol::new(
            InternedString::from("$root"),
            InternedString::from("$root"),
            SymbolKind::Module(0),
        );

        let mut module_path_to_id = HashMap::new();
        module_path_to_id.insert(InternedString::from("$root"), 0);

        SymbolTable {
            symbols: vec![root],
            functions: Vec::new(),
            types: Vec::new(),
            modules: vec![ModuleInfo {
                path: InternedString::from("$root"),
                root_symbol_id: 0,
            }],
            module_path_to_id,
            symbol_chain: vec![0],
            monomorphization_cache: HashMap::new(),
            function_monomorphization_cache: HashMap::new(),
        }
    }

    pub fn push_symbol(&mut self, symbol: Symbol) {
        let current_id = *self.symbol_chain.last().unwrap();
        let symbol_id = self.symbols.len() as SymbolId;
        let symbol_name = symbol.name.clone();
        self.symbols.push(symbol);

        self.symbols[current_id as usize]
            .children
            .insert(symbol_name, symbol_id);
        self.symbol_chain.push(symbol_id);
    }

    /// Insert a symbol into the current scope without pushing it onto the symbol_chain
    pub fn insert_symbol(&mut self, symbol: Symbol) -> SymbolId {
        let current_id = *self.symbol_chain.last().unwrap();
        let symbol_id = self.symbols.len() as SymbolId;
        let symbol_name = symbol.name.clone();
        self.symbols.push(symbol);

        self.symbols[current_id as usize]
            .children
            .insert(symbol_name, symbol_id);
        symbol_id
    }

    /// Insert a symbol into the module's **root** scope regardless of the
    /// current symbol chain. Used for compiler-synthesized top-level functions
    /// (e.g. default-value thunks) that must be resolvable by name from another
    /// module via `CallExternal`.
    pub fn insert_symbol_at_root(&mut self, symbol: Symbol) -> SymbolId {
        let symbol_id = self.symbols.len() as SymbolId;
        let symbol_name = symbol.name.clone();
        self.symbols.push(symbol);
        self.symbols[0].children.insert(symbol_name, symbol_id);
        symbol_id
    }

    /// Insert a symbol as a child of `parent_id`, regardless of the current
    /// symbol chain. Used to hang a monomorphized type's methods off its
    /// synthesized type symbol, which is what the runtime vtable is built from.
    pub fn insert_symbol_under(&mut self, parent_id: SymbolId, symbol: Symbol) -> SymbolId {
        let symbol_id = self.symbols.len() as SymbolId;
        let symbol_name = symbol.name.clone();
        self.symbols.push(symbol);
        self.symbols[parent_id as usize]
            .children
            .insert(symbol_name, symbol_id);
        symbol_id
    }

    pub fn find_symbol_in_scope(&self, name: &str) -> Option<SymbolId> {
        for symbol_id in self.symbol_chain.iter().rev() {
            let symbol = &self.symbols[*symbol_id as usize];
            if symbol.name == name {
                return Some(*symbol_id);
            }

            if let Some(child_id) = symbol.children.get(name) {
                return Some(*child_id);
            }
        }

        None
    }

    pub fn get_symbol(&self, symbol_id: SymbolId) -> Option<&Symbol> {
        self.symbols.get(symbol_id as usize)
    }

    /// Find the symbol representing a type_id within this symbol table, matching qualified name to avoid collisions.
    pub fn find_symbol_for_type(&self, type_id: TypeId) -> Option<SymbolId> {
        let type_def = self.types.get(type_id as usize)?;
        let target_qualified_name = match type_def {
            TypeDefinition::Struct(s) => &s.qualified_name,
            TypeDefinition::Enum(e) => &e.qualified_name,
            TypeDefinition::Proto(p) => &p.qualified_name,
        };
        self.symbols.iter().enumerate().find_map(|(i, s)| {
            if let SymbolKind::Type(tid) = s.kind
                && tid == type_id
                && &s.qualified_name == target_qualified_name
            {
                return Some(i as SymbolId);
            }
            None
        })
    }

    pub fn to_primitive_type(name: &str) -> Option<Type> {
        match name {
            "int" => Some(Type::Primitive(PrimitiveType::Int)),
            "float" => Some(Type::Primitive(PrimitiveType::Float)),
            "bool" => Some(Type::Primitive(PrimitiveType::Bool)),
            "string" => Some(Type::Primitive(PrimitiveType::String)),
            "unit" => Some(Type::Primitive(PrimitiveType::Unit)),
            _ => None,
        }
    }

    pub fn to_ffi_primitive_type(name: &str) -> Option<Type> {
        match name {
            "i8" => Some(Type::Primitive(PrimitiveType::I8)),
            "u8" => Some(Type::Primitive(PrimitiveType::U8)),
            "i16" => Some(Type::Primitive(PrimitiveType::I16)),
            "u16" => Some(Type::Primitive(PrimitiveType::U16)),
            "i32" => Some(Type::Primitive(PrimitiveType::I32)),
            "u32" => Some(Type::Primitive(PrimitiveType::U32)),
            "i64" => Some(Type::Primitive(PrimitiveType::I64)),
            "u64" => Some(Type::Primitive(PrimitiveType::U64)),
            _ => None,
        }
    }

    pub fn find_type_in_scope(&self, name: &str) -> Option<Type> {
        // Special handling: inside a struct's scope, `Self` refers to the enclosing type.
        if name == "Self"
            && let Some(enclose_type) =
                self.find_nearest_symbol_id_by_kind(SymbolKind::discriminant_of_type())
        {
            let type_symbol = self.get_symbol(*enclose_type).unwrap();
            if let SymbolKind::Type(id) = type_symbol.kind
                && let Some(type_def) = self.types.get(id as usize)
            {
                // Determine the actual type kind
                return match type_def {
                    TypeDefinition::Struct(_) => Some(Type::Struct(id)),
                    TypeDefinition::Enum(_) => Some(Type::Enum(id)),
                    TypeDefinition::Proto(_) => Some(Type::Proto(id)),
                };
            }
        }

        let primitive_type = Self::to_primitive_type(name);
        if primitive_type.is_some() {
            return primitive_type;
        }

        let symbol_id = self.find_symbol_in_scope(name)?;
        let symbol = self.get_symbol(symbol_id)?;
        match &symbol.kind {
            SymbolKind::Type(id) => {
                if let Some(type_def) = self.types.get(*id as usize) {
                    // Determine the actual type kind
                    match type_def {
                        TypeDefinition::Struct(_) => Some(Type::Struct(*id)),
                        TypeDefinition::Enum(_) => Some(Type::Enum(*id)),
                        TypeDefinition::Proto(_) => Some(Type::Proto(*id)),
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn find_module_id(&self, path: &str) -> Option<ModuleId> {
        self.module_path_to_id.get(path).cloned()
    }

    pub fn get_module(&self, module_id: ModuleId) -> Option<&ModuleInfo> {
        self.modules.get(module_id as usize)
    }

    pub fn register_module(&mut self, path: InternedString, root_symbol_id: SymbolId) -> ModuleId {
        if let Some(id) = self.module_path_to_id.get(&*path) {
            return *id;
        }
        let id = self.modules.len() as ModuleId;
        self.modules.push(ModuleInfo {
            path: path.clone(),
            root_symbol_id,
        });
        self.module_path_to_id.insert(path, id);
        id
    }

    pub fn pop_symbol(&mut self) {
        self.symbol_chain.pop();
    }

    /// Push an existing symbol (by ID) onto the symbol chain for scoping.
    /// Used in two-pass compilation: pass 1 registers the symbol, pass 2 pushes
    /// it back onto the chain to generate the body.
    pub fn push_existing_symbol(&mut self, symbol_id: SymbolId) {
        self.symbol_chain.push(symbol_id);
    }

    /// Find a symbol by name in the current scope chain, returning its ID.
    pub fn find_symbol(&self, name: &str) -> Option<SymbolId> {
        self.find_symbol_in_scope(name)
    }

    pub fn find_symbol_by_qualified_name(&self, qualified_name: &str) -> Option<&Symbol> {
        self.symbols
            .iter()
            .find(|s| s.qualified_name == qualified_name)
    }

    pub fn get_new_symbol_qualified_name(&self, name: &str) -> InternedString {
        let qn = self
            .get_current_symbol()
            .map(|symbol| symbol.qualified_name.to_string())
            .unwrap_or_default()
            + "."
            + name;
        InternedString::from(qn)
    }

    // Function management
    pub fn add_function(&mut self, func: Function) -> FunctionId {
        let func_id = self.functions.len() as FunctionId;
        self.functions.push(func);
        func_id
    }

    pub fn get_function(&self, func_id: FunctionId) -> &Function {
        &self.functions[func_id as usize]
    }

    pub fn get_function_mut(&mut self, func_id: FunctionId) -> &mut Function {
        &mut self.functions[func_id as usize]
    }

    // Type management
    pub fn add_type(&mut self, ty: TypeDefinition) -> TypeId {
        let type_id = self.types.len() as TypeId;
        self.types.push(ty);
        type_id
    }

    pub fn get_type(&self, type_id: TypeId) -> &TypeDefinition {
        &self.types[type_id as usize]
    }

    pub fn get_type_checked(&self, type_id: TypeId) -> Option<&TypeDefinition> {
        self.types.get(type_id as usize)
    }

    pub fn get_type_mut(&mut self, type_id: TypeId) -> &mut TypeDefinition {
        &mut self.types[type_id as usize]
    }

    pub fn update_type(&mut self, type_id: TypeId, ty: TypeDefinition) {
        self.types[type_id as usize] = ty;
    }

    // Backward compatibility methods
    #[deprecated(note = "Use add_type() or add_function() instead")]
    pub fn add_udt(&mut self, udt: TypeDefinition) -> TypeId {
        self.add_type(udt)
    }

    #[deprecated(note = "Use get_type() instead")]
    pub fn get_udt(&self, type_id: TypeId) -> &TypeDefinition {
        self.get_type(type_id)
    }

    pub fn get_current_symbol(&self) -> Option<&Symbol> {
        self.symbol_chain
            .last()
            .and_then(|id| self.symbols.get(*id as usize))
    }

    pub fn get_current_symbol_mut(&mut self) -> Option<&mut Symbol> {
        self.symbol_chain
            .last()
            .and_then(|id| self.symbols.get_mut(*id as usize))
    }

    /// Add a method to a struct's method list
    pub fn add_method_to_struct(&mut self, struct_type_id: TypeId, func_id: FunctionId) {
        if let TypeDefinition::Struct(s) = &mut self.types[struct_type_id as usize] {
            s.methods.push(func_id);
        }
    }

    /// Add a method to an enum's method list
    pub fn add_method_to_enum(&mut self, enum_type_id: TypeId, func_id: FunctionId) {
        if let TypeDefinition::Enum(e) = &mut self.types[enum_type_id as usize] {
            e.methods.push(func_id);
        }
    }
}

#[derive(Debug)]
pub enum LocalSymbolScopeError {
    NoScopePushed,
}

pub type LocalSymbolScopeResult<T> = Result<T, LocalSymbolScopeError>;

#[derive(Debug, Clone)]
pub struct Variable {
    pub name: InternedString,
    pub ty: Type,
    pub is_mutable: bool,
}

#[derive(Debug)]
pub struct LexicalScope {
    var_ids: Vec<u32>,
}

#[derive(Debug)]
pub struct LocalSymbolScope {
    pub scopes: Vec<LexicalScope>,
    pub locals: Vec<Variable>,
    pub params: Vec<Variable>,
    pub(crate) exposed: std::collections::HashSet<(u32, bool)>,
}

impl LocalSymbolScope {
    pub fn new(params: Vec<Variable>) -> Self {
        LocalSymbolScope {
            scopes: Vec::new(),
            locals: Vec::new(),
            params,
            exposed: std::collections::HashSet::new(),
        }
    }

    pub fn set_params(&mut self, params: Vec<Variable>) {
        self.params = params;
    }

    pub fn add_variable(
        &mut self,
        name: InternedString,
        var_type: Type,
        is_mutable: bool,
    ) -> LocalSymbolScopeResult<u32> {
        if self.scopes.is_empty() {
            Err(LocalSymbolScopeError::NoScopePushed)
        } else {
            let var_id = self.locals.len() as u32;
            self.locals.push(Variable {
                name,
                ty: var_type,
                is_mutable,
            });
            self.scopes.last_mut().unwrap().var_ids.push(var_id);
            Ok(var_id)
        }
    }

    pub fn find_variable(&self, name: &str) -> Option<u32> {
        for scope in self.scopes.iter().rev() {
            for var in scope.var_ids.iter().rev() {
                if self.locals[*var as usize].name == name {
                    return Some(*var);
                }
            }
        }

        None
    }

    pub fn find_param(&self, name: &str) -> Option<u32> {
        for (id, param) in self.params.iter().enumerate() {
            if param.name == name {
                return Some(id as u32);
            }
        }

        None
    }

    pub fn get_variable_type(&self, var_id: u32) -> Type {
        self.locals[var_id as usize].ty.clone()
    }

    pub fn get_param_type(&self, param_id: u32) -> Type {
        self.params[param_id as usize].ty.clone()
    }

    pub fn is_variable_mutable(&self, var_id: u32) -> bool {
        self.locals[var_id as usize].is_mutable
    }

    pub fn push_scope(&mut self) {
        let scope = LexicalScope {
            var_ids: Vec::new(),
        };
        self.scopes.push(scope);
    }

    pub fn pop_scope(&mut self) {
        if !self.scopes.is_empty() {
            self.scopes.pop();
        } else {
            panic!("No scope to pop");
        }
    }

    pub(crate) fn current_scope_variables(&self) -> Vec<u32> {
        self.scopes
            .last()
            .map(|scope| scope.var_ids.clone())
            .unwrap_or_default()
    }
}
