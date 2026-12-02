use core::panic;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

use crate::{
    ast::{
        Attribute, EnumVariant, Expression, FunctionDeclaration, Identifier, ProtoMethod,
        Statement, StructField, StructMethod, TypeParameter,
    },
    bytecode::builder::ByteCodeBuilder,
    intern::InternedString,
    semantic::{
        Function, FunctionId, LocalSymbolScope, PrimitiveType, Struct, Symbol, SymbolKind,
        SymbolTable, Type, TypeDefinition, TypeId, Variable,
    },
};

use super::Module;

/// A module-level binding (thread-local global variable).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModuleVariable {
    pub name: InternedString,
    pub ty: Type,
    pub is_mutable: bool,
    pub is_pub: bool,
    pub var_id: u32, // index into module-level variable storage
}

mod args;
mod control_flow;
pub(crate) use control_flow::LoopContext;
mod call;
mod defaults;
mod enums;
mod expression;
mod helpers;
mod monomorph;
mod patterns;
mod places;
mod sam;
mod statement;
mod structs;
mod type_check;
mod xgeneric;

use crate::errors::{SemanticError, SourcePos};

pub type SaResult<T> = Result<T, SemanticError>;

/// State carried between the three Pass 1b sub-passes (shape resolution,
/// method-signature registration, and method-body generation).
///
/// Splitting the per-type data this way lets every same-module type reach
/// the method-body sub-pass with full visibility into every other type's
/// shape and method signatures, so constructors and cross-type method
/// calls can be lowered regardless of declaration order.
enum PendingType {
    Struct {
        type_id: TypeId,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        fields: Vec<StructField>,
        methods: Vec<StructMethod>,
    },
    Enum {
        type_id: TypeId,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        values: Vec<EnumVariant>,
        methods: Vec<StructMethod>,
    },
    Proto {
        type_id: TypeId,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        bases: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        methods: Vec<ProtoMethod>,
    },
}

// Synthetic position values for compiler-generated code (e.g., monomorphization)
pub(super) const SYNTHETIC_LINE: usize = 0;
pub(super) const SYNTHETIC_COL: usize = 0;

fn block_diverges(body: &[Statement]) -> bool {
    matches!(
        body.last(),
        Some(Statement::Return { .. }) | Some(Statement::Throw(_))
    )
}

pub struct ExternSymbolId {
    pub module_path: InternedString,
    pub symbol_id: u32,
}

#[derive(Clone)]
struct InlineFunction {
    param_names: Vec<InternedString>,
    expression: Expression,
}

fn inlineable_expression(expression: &Expression) -> bool {
    match expression {
        Expression::Identifier(_)
        | Expression::IntegerLiteral(_)
        | Expression::FloatLiteral(_)
        | Expression::StringLiteral(_)
        | Expression::BooleanLiteral(_) => true,
        Expression::Unary { right, .. } => inlineable_expression(right),
        Expression::Binary { left, right, .. } => {
            inlineable_expression(left) && inlineable_expression(right)
        }
        Expression::Cast { expression, .. } => inlineable_expression(expression),
        _ => false,
    }
}

pub struct Generator {
    pub(super) builder: ByteCodeBuilder,
    pub(super) symbol_table: SymbolTable,
    pub(super) local_scope: Option<LocalSymbolScope>,
    pub(super) enclosing_return_types: Vec<Type>,
    pub(super) pending_monomorphizations: Vec<(
        u32,
        FunctionId,
        Vec<Statement>,
        Vec<InternedString>,
        Vec<Type>,
        Option<Type>,
        std::collections::HashMap<InternedString, Type>,
    )>,
    pub(super) module_provider: Box<dyn crate::ModuleProvider>,
    pub(super) imported_modules: std::collections::HashMap<InternedString, Module>,
    pub(super) compiling_modules: Rc<RefCell<std::collections::HashSet<InternedString>>>,
    compiled_module_cache: Rc<RefCell<HashMap<InternedString, Module>>>,
    pub(super) _current_module_path: InternedString,
    inline_functions: HashMap<u32, InlineFunction>,
    inline_substitutions: HashMap<InternedString, Expression>,
    // Track which local variables have been moved (by their index in locals array)
    pub(super) moved_variables: std::collections::HashSet<u32>,
    // Track which parameters have been moved (by their index in params array)
    pub(super) moved_params: std::collections::HashSet<u32>,
    // Stack of loop contexts for nested loops
    pub(super) loop_context_stack: Vec<LoopContext>,
    // String constant pool for string literals
    pub(super) string_constants: Vec<String>,
    pub(super) string_constant_ids: std::collections::HashMap<String, u32>,
    // Track the containing type when generating methods (for Self resolution)
    pub(super) current_self_type: Option<Type>,
    /// Type parameters bound to concrete types while a monomorphized body is
    /// generated, so a body may name them in *type* position (`let x: T = ..`,
    /// `Wrapper<T>(x)`). Consulted by `get_semantic_type` ahead of scope
    /// lookup — a type parameter shadows any same-named type in scope, exactly
    /// as it does in the signature.
    pub(super) active_type_bindings: std::collections::HashMap<InternedString, Type>,
    pub(super) is_compiling_builtin: bool,
    // Track type parameters of the enclosing generic type (struct/enum) when processing methods
    pub(super) enclosing_type_params: Vec<InternedString>,
    // Track proto bounds of the enclosing generic type's type parameters (parallel to enclosing_type_params)
    pub(super) enclosing_type_param_bounds: Vec<Vec<InternedString>>,
    // Module-level bindings (thread-local globals)
    pub(super) module_variables: Vec<ModuleVariable>,
    // Track type_tag uniqueness across @foreign protos in this module.
    // Maps type_tag -> (line, col) of the proto declaration that first claimed it.
    pub(super) seen_foreign_type_tags: std::collections::HashMap<InternedString, (usize, usize)>,
    // Counter for synthesizing unique names for SAM-coerced anonymous
    // closure structs (§L2). Reset is not necessary across modules
    // because struct names live under the current symbol scope's
    // qualified name.
    pub(super) sam_anon_counter: u32,
    // Counter for synthesizing unique hidden-local names in `for-in` loops
    // (`$for_arr_N`, `$for_len_N`, `$for_i_N`).
    pub(super) for_in_counter: u32,
    // Counter for synthesizing unique hidden-local names used by compound
    // assignment to an array element (`$cassign_idx_N`, `$cassign_val_N`).
    pub(super) compound_assign_counter: u32,
    // Default expressions queued during declaration processing, compiled into
    // thunks in pass 1c (see `defaults.rs`).
    pub(in crate::bytecode) pending_defaults: Vec<defaults::PendingDefault>,
    // Counter for synthesizing unique default-thunk names.
    pub(super) default_thunk_counter: u32,
    // Root-scope symbol id of each default thunk compiled in this module.
    pub(super) default_thunk_symbols: std::collections::HashMap<InternedString, u32>,
    // Instantiations importers have asked each module to materialize. Shared by
    // every generator in one compilation (see `xgeneric.rs`).
    pub(super) generic_requests:
        Rc<RefCell<HashMap<InternedString, Vec<xgeneric::GenericRequest>>>>,
    /// Type instantiations importers need from each module, shared by every
    /// generator in the compilation (see `xgeneric::GenericTypeRequest`).
    pub(super) generic_type_requests:
        Rc<RefCell<HashMap<InternedString, Vec<xgeneric::GenericTypeRequest>>>>,
    // Request key -> root-scope alias name, for the module being compiled.
    pub(super) generic_instantiations: HashMap<String, String>,
    // (monomorphized symbol id, root-scope alias id) pairs awaiting an address.
    pub(super) generic_alias_symbols: Vec<(u32, u32)>,
}

impl Generator {
    /// Resolve a symbol exported from an imported module by name
    fn resolve_module_member<'a>(
        &'a self,
        module_path: &str,
        member: &str,
    ) -> Option<&'a crate::semantic::Symbol> {
        let module = self.imported_modules.get(module_path)?;
        let root = module.symbols.first()?;
        let child_id = root.children.get(member)?;
        let symbol = module.symbols.get(*child_id as usize)?;
        self.imported_symbol_is_public(module, symbol)
            .then_some(symbol)
    }

    pub(super) fn imported_symbol_is_public(
        &self,
        module: &Module,
        symbol: &crate::semantic::Symbol,
    ) -> bool {
        match symbol.kind {
            SymbolKind::Function { func_id, .. } => module
                .functions
                .get(func_id as usize)
                .is_some_and(|function| function.is_pub),
            SymbolKind::Type(type_id) => module
                .types
                .get(type_id as usize)
                .is_some_and(Self::type_definition_is_public),
            SymbolKind::Module(_) => true,
            SymbolKind::Constant(_) | SymbolKind::HostMethod { .. } => false,
        }
    }

    pub(super) fn type_definition_is_public(type_def: &TypeDefinition) -> bool {
        match type_def {
            TypeDefinition::Struct(s) => s.is_pub,
            TypeDefinition::Enum(e) => e.is_pub,
            TypeDefinition::Proto(p) => p.is_pub,
        }
    }

    /// Resolve a pub module-level variable from an imported module by name
    fn resolve_module_variable<'a>(
        &'a self,
        module_path: &str,
        var_name: &str,
    ) -> Option<&'a ModuleVariable> {
        let module = self.imported_modules.get(module_path)?;
        module.module_variable_by_name(var_name, true)
    }

    pub fn new(module_provider: Box<dyn crate::ModuleProvider>) -> Self {
        Self::new_with_module_path(module_provider, "$root")
    }

    pub fn new_with_module_path(
        module_provider: Box<dyn crate::ModuleProvider>,
        module_path: &str,
    ) -> Self {
        let module_path = InternedString::from(module_path);
        let mut generator = Generator {
            builder: ByteCodeBuilder::new(),
            symbol_table: SymbolTable::new(),
            local_scope: None,
            pending_monomorphizations: Vec::new(),
            module_provider,
            imported_modules: std::collections::HashMap::new(),
            compiling_modules: Rc::new(RefCell::new(std::collections::HashSet::new())),
            compiled_module_cache: Rc::new(RefCell::new(HashMap::new())),
            _current_module_path: module_path.clone(),
            inline_functions: HashMap::new(),
            inline_substitutions: HashMap::new(),
            moved_variables: std::collections::HashSet::new(),
            moved_params: std::collections::HashSet::new(),
            loop_context_stack: Vec::new(),
            string_constants: Vec::new(),
            string_constant_ids: std::collections::HashMap::new(),
            current_self_type: None,
            active_type_bindings: std::collections::HashMap::new(),
            is_compiling_builtin: false,
            enclosing_type_params: Vec::new(),
            enclosing_type_param_bounds: Vec::new(),
            enclosing_return_types: Vec::new(),
            module_variables: Vec::new(),
            seen_foreign_type_tags: std::collections::HashMap::new(),
            sam_anon_counter: 0,
            for_in_counter: 0,
            compound_assign_counter: 0,
            pending_defaults: Vec::new(),
            default_thunk_counter: 0,
            default_thunk_symbols: std::collections::HashMap::new(),
            generic_requests: Rc::new(RefCell::new(HashMap::new())),
            generic_type_requests: Rc::new(RefCell::new(HashMap::new())),
            generic_instantiations: HashMap::new(),
            generic_alias_symbols: Vec::new(),
        };
        if module_path.as_str() != "$root" {
            if let Some(root) = generator.symbol_table.symbols.get_mut(0) {
                root.name = module_path.clone();
                root.qualified_name = module_path.clone();
                root.kind = crate::semantic::SymbolKind::Module(0);
            }
            if let Some(root_info) = generator.symbol_table.modules.get_mut(0) {
                root_info.path = module_path;
            }
        }
        generator
    }

    pub fn generate(&mut self, statements: Vec<Statement>) -> SaResult<Module> {
        // Eagerly load the builtin module so that builtin intrinsic functions
        // (e.g. __script_dir__) are in scope for all user code.
        self.load_builtin();

        // Three-pass compilation for forward reference support:
        // Pass 1: Process all type/function/module-binding declarations (register signatures)
        // Pass 2: Generate function bodies
        // Pass 3: Generate module-level binding initializers and other executable statements

        // Separate declarations, module-level bindings, and other executable statements
        let mut declarations = Vec::new();
        let mut module_level_lets = Vec::new();
        let mut other_statements = Vec::new();
        for statement in statements {
            match &statement {
                Statement::FunctionDeclaration(_)
                | Statement::StructDeclaration { .. }
                | Statement::EnumDeclaration { .. }
                | Statement::ProtoDeclaration { .. }
                | Statement::Import { .. } => {
                    declarations.push(statement);
                }
                // Module-level let bindings (when local_scope is None, we're at module level)
                Statement::Let { .. } if self.local_scope.is_none() => {
                    module_level_lets.push(statement);
                }
                _ => {
                    other_statements.push(statement);
                }
            }
        }

        // Pass 1a: Register declaration names/signatures only, no type bodies or function bodies.
        // Type names are reserved before resolving fields/variants/method signatures so recursive
        // and mutually-recursive declarations can refer to each other.
        let mut function_decls = Vec::new();
        let mut pending_type_decls: Vec<PendingType> = Vec::new();
        for statement in declarations {
            match statement {
                Statement::Import { module_path, alias } => {
                    self.generate_import(module_path, alias)?;
                }
                Statement::StructDeclaration {
                    is_pub,
                    name,
                    attributes,
                    conformance,
                    type_parameters,
                    fields,
                    methods,
                } => {
                    let type_id = self.register_struct_decl(
                        is_pub,
                        name.clone(),
                        attributes.clone(),
                        conformance.clone(),
                        type_parameters.clone(),
                    )?;
                    pending_type_decls.push(PendingType::Struct {
                        type_id,
                        is_pub,
                        name,
                        attributes,
                        conformance,
                        type_parameters,
                        fields,
                        methods,
                    });
                }
                Statement::EnumDeclaration {
                    is_pub,
                    name,
                    attributes,
                    conformance,
                    type_parameters,
                    values,
                    methods,
                } => {
                    let type_id = self.register_enum_decl(
                        is_pub,
                        name.clone(),
                        attributes.clone(),
                        conformance.clone(),
                        type_parameters.clone(),
                    )?;
                    pending_type_decls.push(PendingType::Enum {
                        type_id,
                        is_pub,
                        name,
                        attributes,
                        conformance,
                        type_parameters,
                        values,
                        methods,
                    });
                }
                Statement::ProtoDeclaration {
                    is_pub,
                    name,
                    attributes,
                    bases,
                    type_parameters,
                    methods,
                } => {
                    let type_id = self.register_proto_decl(
                        is_pub,
                        name.clone(),
                        attributes.clone(),
                        type_parameters.clone(),
                    )?;
                    pending_type_decls.push(PendingType::Proto {
                        type_id,
                        is_pub,
                        name,
                        attributes,
                        bases,
                        type_parameters,
                        methods,
                    });
                }
                Statement::FunctionDeclaration(decl) => {
                    function_decls.push(decl);
                }
                _ => unreachable!(),
            }
        }

        // Register top-level function signatures after all top-level type names are known.
        for decl in &function_decls {
            self.register_function_signature(decl)?;
        }

        // Pass 1a-bis: Register module-level binding signatures (type, mutability, visibility)
        // before generating any function/method bodies so name lookup in those bodies can find
        // module-level `pub let` constants regardless of declaration order.
        for statement in &module_level_lets {
            if let Statement::Let {
                is_pub,
                is_mutable,
                identifier,
                type_annotation,
                ..
            } = statement
            {
                self.register_module_level_binding(
                    *is_pub,
                    *is_mutable,
                    identifier,
                    type_annotation.as_ref(),
                )?;
            }
        }

        // Pass 1b is split into three sub-passes so forward references between
        // same-module struct/enum constructors and method calls resolve
        // regardless of declaration order:
        //
        //   1b-shape:        resolve fields / variants / proto methods and
        //                    write the final shape (with empty `methods`) to
        //                    the symbol table.
        //   1b-method-sigs:  register every struct/enum method signature.
        //   1b-method-bodies: generate every struct/enum method body, then
        //                    run conformance checking (which queries
        //                    signatures via `find_type_method`, not bodies).
        for pending in &pending_type_decls {
            match pending {
                PendingType::Struct {
                    type_id,
                    is_pub,
                    name,
                    attributes,
                    conformance,
                    type_parameters,
                    fields,
                    ..
                } => {
                    self.resolve_struct_shape(
                        *type_id,
                        *is_pub,
                        name,
                        attributes,
                        conformance,
                        type_parameters,
                        fields,
                    )?;
                }
                PendingType::Enum { .. } | PendingType::Proto { .. } => {}
            }
        }
        // Resolve enums after structs so enum variant payloads referencing
        // struct types see them fully shape-resolved. Resolve protos last so
        // any synthesized foreign carrier struct lands after user types.
        for pending in &mut pending_type_decls {
            if let PendingType::Enum {
                type_id,
                is_pub,
                name,
                attributes,
                conformance,
                type_parameters,
                values,
                ..
            } = pending
            {
                self.resolve_enum_shape(
                    *type_id,
                    *is_pub,
                    name,
                    attributes,
                    conformance,
                    type_parameters,
                    std::mem::take(values),
                )?;
            }
        }
        for pending in &mut pending_type_decls {
            if let PendingType::Proto {
                type_id,
                is_pub,
                name,
                attributes,
                bases,
                type_parameters,
                methods,
            } = pending
            {
                self.resolve_proto_decl(
                    *type_id,
                    *is_pub,
                    name.clone(),
                    std::mem::take(attributes),
                    std::mem::take(bases),
                    std::mem::take(type_parameters),
                    std::mem::take(methods),
                )?;
            }
        }

        let local_protos = pending_type_decls
            .iter()
            .filter_map(|pending| match pending {
                PendingType::Proto { type_id, name, .. } => Some((*type_id, name.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        self.finalize_proto_declarations(&local_protos)?;

        // Pass 1b-method-sigs: every type's shape is now visible, so method
        // signatures can refer to any same-module type, and qualified
        // cross-type calls in method bodies will resolve in the next pass.
        for pending in &pending_type_decls {
            match pending {
                PendingType::Struct {
                    type_id,
                    type_parameters,
                    methods,
                    ..
                } => {
                    self.register_struct_methods(*type_id, type_parameters, methods)?;
                }
                PendingType::Enum {
                    type_id,
                    type_parameters,
                    methods,
                    ..
                } => {
                    self.register_enum_methods(*type_id, type_parameters, methods)?;
                }
                PendingType::Proto { .. } => {}
            }
        }

        // Pass 1b-method-bodies: every method signature is registered, so
        // bodies can construct or call into any same-module type freely.
        for pending in pending_type_decls {
            match pending {
                PendingType::Struct {
                    type_id,
                    name,
                    type_parameters,
                    methods,
                    ..
                } => {
                    self.generate_struct_method_bodies_and_check_conformance(
                        type_id,
                        &name,
                        &type_parameters,
                        methods,
                    )?;
                }
                PendingType::Enum {
                    type_id,
                    name,
                    type_parameters,
                    methods,
                    ..
                } => {
                    self.generate_enum_method_bodies_and_check_conformance(
                        type_id,
                        &name,
                        &type_parameters,
                        methods,
                    )?;
                }
                PendingType::Proto { .. } => {}
            }
        }
        // Pass 1c: compile the body of every default-value thunk. Deferred to
        // here so a default may name a module-level binding (registered in
        // pass 1a-bis) or an associated constant (registered in
        // pass 1b-method-sigs) regardless of declaration order. See
        // `defaults.rs`.
        self.generate_default_thunks()?;

        // Pass 2: Generate function bodies
        for decl in function_decls {
            self.generate_function_body(decl)?;
        }

        // Pass 3: Generate module-level binding initializers (in declaration order)
        let module_init_address = if !self.module_variables.is_empty() {
            let init_addr = self.builder.next_address();
            for statement in module_level_lets {
                if let Statement::Let {
                    identifier,
                    expression,
                    ..
                } = statement
                {
                    self.generate_module_level_init(identifier, expression)?;
                }
            }
            // Emit Ret so the init function returns control after initialization
            self.builder.ret();
            Some(init_addr)
        } else {
            None
        };

        // Pass 3b: Generate other executable statements
        for statement in other_statements {
            self.generate_statement(statement)?;
        }
        // Materialize the generic instantiations importers asked this module
        // for, before draining the monomorphization queue that they populate.
        self.fulfil_generic_type_requests()?;
        self.fulfil_generic_requests()?;

        // Generate bytecode for all pending monomorphizations
        // These were deferred to avoid inline generation during function bodies
        while !self.pending_monomorphizations.is_empty() {
            // Take all pending monomorphizations
            let pending = std::mem::take(&mut self.pending_monomorphizations);

            for (symbol_id, func_id, body, param_names, params, self_type, type_bindings) in pending
            {
                let monomorph_return_type =
                    self.symbol_table.get_function(func_id).return_type.clone();
                let diverges = block_diverges(&body);

                // Generate the monomorphized function's bytecode
                let address = self.builder.next_address();

                // Update the symbol's address
                if let Some(sym) = self.symbol_table.symbols.get_mut(symbol_id as usize)
                    && let SymbolKind::Function {
                        address: ref mut func_addr,
                        ..
                    } = sym.kind
                {
                    *func_addr = address;
                }

                // Set up local scope and generate body
                let variables: Vec<Variable> = param_names
                    .iter()
                    .zip(params.iter())
                    .map(|(name, ty)| Variable {
                        name: name.clone(),
                        ty: ty.clone(),
                        is_mutable: false, // Parameters are immutable
                    })
                    .collect();

                let saved_local_scope = self.local_scope.take();
                // A monomorphized *method* body may name `Self`; bind it to the
                // concrete instantiation rather than the base declaration.
                let saved_self_type = self.current_self_type.take();
                if self_type.is_some() {
                    self.current_self_type = self_type.clone();
                }
                let saved_type_bindings =
                    std::mem::replace(&mut self.active_type_bindings, type_bindings);
                self.clear_moved_variables(); // Clear moved variables when entering new function
                self.local_scope = Some(LocalSymbolScope::new(variables));

                self.enclosing_return_types
                    .push(monomorph_return_type.clone());
                let block_result = self.generate_block(body, vec![]);
                self.enclosing_return_types.pop();
                let block_type = match block_result {
                    Ok(block_type) => block_type,
                    Err(err) => {
                        self.local_scope = saved_local_scope;
                        self.current_self_type = saved_self_type;
                        self.active_type_bindings = saved_type_bindings;
                        return Err(err);
                    }
                };
                self.local_scope = saved_local_scope;
                self.current_self_type = saved_self_type;
                self.active_type_bindings = saved_type_bindings;

                if !diverges {
                    self.coerce_implicit_return(&block_type, &monomorph_return_type, None)?;
                }
                self.builder.ret();
            }
        }

        // Thunks reserved while generating bodies (nested function declarations
        // and monomorphizations) are compiled last, so their bytecode never
        // lands in the middle of another function.
        self.generate_default_thunks()?;

        self.patch_generic_aliases();

        let module_var_count = self.module_variables.len() as u32;

        Ok(Module {
            instructions: self.builder.get_bytecode(),
            symbols: self.symbol_table.symbols.clone(),
            functions: self.symbol_table.functions.clone(),
            types: self.symbol_table.types.clone(),
            string_constants: self.string_constants.clone(),
            // Take the latest compiled copy of each import: a module can be
            // recompiled after this generator first imported it, to materialize
            // a generic instantiation requested elsewhere in the program.
            imported_modules: std::mem::take(&mut self.imported_modules)
                .into_iter()
                .map(|(k, v)| {
                    let latest = self
                        .compiled_module_cache
                        .borrow()
                        .get(&k)
                        .cloned()
                        .unwrap_or(v);
                    (k.to_string(), Box::new(latest))
                })
                .collect(),
            module_var_count,
            module_init_address,
            module_variables: self.module_variables.clone(),
            generic_instantiations: std::mem::take(&mut self.generic_instantiations)
                .into_iter()
                .collect(),
            decoded_instructions: Vec::new(),
            byte_to_instruction: std::collections::HashMap::new(),
            instruction_to_byte: Vec::new(),
            call_targets: Vec::new(),
            symbol_dispatch: Vec::new(),
            proto_method_metas: std::collections::HashMap::new(),
            external_var_targets: Vec::new(),
            external_call_targets: Vec::new(),
            module_variable_ids: self
                .module_variables
                .iter()
                .map(|var| (var.name.to_string(), var.var_id))
                .collect(),
            shared_string_constants: Vec::new(),
        })
    }

    /// Register a module-level binding's signature (Pass 1b).
    /// Validates type annotation, type restrictions, and records the binding.
    fn register_module_level_binding(
        &mut self,
        is_pub: bool,
        is_mutable: bool,
        identifier: &crate::ast::Identifier,
        type_annotation: Option<&crate::ast::Type>,
    ) -> SaResult<()> {
        // Type annotation is REQUIRED for module-level bindings (§1.3.1)
        let ast_type = type_annotation.ok_or_else(|| {
            SemanticError::Other(format!(
                "Module-level binding '{}' requires a type annotation",
                identifier.name
            ))
        })?;

        let ty = self.get_semantic_type(ast_type)?;

        // Module-level bindings MUST NOT have a type that contains ref<T> (§1.3.4)
        if self.type_contains_ref(&ty) {
            return Err(SemanticError::Other(format!(
                "Module-level binding '{}' cannot have a type containing ref<T> (borrowed views are non-escapable)",
                identifier.name
            )));
        }

        // Check for duplicate module-level binding names
        if self
            .module_variables
            .iter()
            .any(|v| v.name == identifier.name)
        {
            return Err(SemanticError::Other(format!(
                "Duplicate module-level binding '{}'",
                identifier.name
            )));
        }

        let var_id = self.module_variables.len() as u32;
        self.module_variables.push(ModuleVariable {
            name: identifier.name.clone(),
            ty,
            is_mutable,
            is_pub,
            var_id,
        });

        Ok(())
    }

    /// Generate initializer code for a module-level binding (Pass 3).
    fn generate_module_level_init(
        &mut self,
        identifier: crate::ast::Identifier,
        expression: Expression,
    ) -> SaResult<()> {
        let mod_var = self
            .module_variables
            .iter()
            .find(|v| v.name == identifier.name)
            .ok_or_else(|| {
                SemanticError::Other(format!(
                    "Module-level binding '{}' not registered",
                    identifier.name
                ))
            })?;

        let expected_type = mod_var.ty.clone();
        let var_id = mod_var.var_id;

        // Set up a temporary local scope so block expressions and other
        // constructs that need a scope work during module-level init
        let saved_local_scope = self.local_scope.take();
        self.local_scope = Some(LocalSymbolScope::new(Vec::new()));

        // Generate the initializer expression
        let result = self.generate_expression_with_expected_type(expression, Some(&expected_type));

        // Restore original scope state
        self.local_scope = saved_local_scope;

        let inferred_ty = result?;

        // Check type compatibility
        if !self.types_compatible(&inferred_ty, &expected_type) {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("inferred type {}", inferred_ty.to_string()),
                rhs: format!("annotated type {}", expected_type.to_string()),
                pos: identifier.pos(),
            });
        }

        // Emit StModVar to store the result
        self.builder.stmodvar(var_id);

        Ok(())
    }

    /// Reject a default expression that cannot be lowered at all. Full checking
    /// happens when the default's thunk is compiled in pass 1c (`defaults.rs`).
    fn validate_parameter_defaults(
        &mut self,
        params: &[Variable],
        declarations: &[crate::ast::Parameter],
    ) -> SaResult<()> {
        for (param, declaration) in params.iter().zip(declarations.iter()) {
            if declaration.default_value.is_some() && self.type_contains_ref(&param.ty) {
                return Err(SemanticError::Other(format!(
                    "Parameter '{}' cannot have a default value: '{}' is a non-escapable ref type",
                    param.name,
                    self.type_to_string(&param.ty)
                )));
            }
        }

        Ok(())
    }

    /// Check if a semantic type contains ref<T> anywhere
    pub(super) fn type_contains_ref(&self, ty: &Type) -> bool {
        match ty {
            Type::Reference(_) | Type::RefMut(_) => true,
            Type::Array(inner) => self.type_contains_ref(inner),
            Type::BoxType(inner) => self.type_contains_ref(inner),
            Type::RetainedReference(inner) => self.type_contains_ref(inner),
            Type::HandleType(inner) => self.type_contains_ref(inner),
            Type::Nullable(inner) => self.type_contains_ref(inner),
            Type::Tuple(elements) => elements.iter().any(|t| self.type_contains_ref(t)),
            Type::Map(key, value) => self.type_contains_ref(key) || self.type_contains_ref(value),
            Type::ProtoGeneric { args, .. } => args.iter().any(|t| self.type_contains_ref(t)),
            // Callable signatures do not store their argument values.
            // Actual closure captures and results are checked separately.
            Type::Function { .. } => false,
            _ => false,
        }
    }

    pub(super) fn ensure_struct_field_visible(
        &self,
        struct_def: &Struct,
        field_index: usize,
        field_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<()> {
        let is_cross_module = struct_def
            .source_module
            .as_ref()
            .is_some_and(|module| module.as_str() != self._current_module_path.as_str());
        let is_public = struct_def
            .field_visibility
            .get(field_index)
            .copied()
            .unwrap_or(true);

        if is_cross_module && !is_public {
            return Err(SemanticError::Other(format!(
                "Field '{}' on struct '{}' is private at line {} column {}",
                field_name, struct_def.qualified_name, line, col
            )));
        }

        Ok(())
    }

    /// Find a module-level variable by name. Returns (var_id, type, is_mutable).
    pub(super) fn find_module_variable(&self, name: &str) -> Option<&ModuleVariable> {
        self.module_variables.iter().find(|v| v.name == name)
    }

    /// Try to load a builtin type on-demand
    pub(super) fn load_builtin(&mut self) {
        // Avoid recursive loading
        if self.is_compiling_builtin {
            return;
        }

        const MODULE_PATH: &str = "builtin";

        // Check if already loaded
        if self.imported_modules.contains_key(MODULE_PATH) {
            return;
        }

        // Load the builtin module
        if let Some(source) = self.module_provider.load_module(MODULE_PATH) {
            match self.compile_module(MODULE_PATH, source) {
                Ok(module) => {
                    // Import top-level public intrinsic functions and public
                    // type aliases from the builtin module into the main
                    // symbol table so they can be referenced without a
                    // module qualifier (e.g. `__script_dir__()`, `Range(0, n)`).
                    self.import_builtin_symbols(&module);

                    // Store the compiled module
                    self.imported_modules
                        .insert(InternedString::from(MODULE_PATH), module);
                }
                Err(e) => {
                    eprintln!("DEBUG try_load_builtin_type: compile error = {:?}", e);
                }
            }
        } else {
            panic!(
                "Builtin module '{}' not found in module provider",
                MODULE_PATH
            );
        }
    }

    /// Import top-level public intrinsic functions and public type aliases
    /// from the builtin module into the main generator's symbol table so they
    /// are callable / referenceable without a module qualifier
    /// (e.g. `__script_dir__()`, `min(a, b)`, `Range(0, n)`,
    /// `struct[Iterable] X { ... }`).
    ///
    /// Type aliases use the same import pipeline as qualified-name access:
    /// `import_type_from_module` reserves a local `TypeId`, remaps fields /
    /// conformance, and tags the import with `source_module = Some("builtin")`
    /// so subsequent method calls (`r.iter()`) dispatch through
    /// `resolve_external_method` → `CallExternal`. A second symbol with the
    /// short name is then inserted in addition to the qualified-name symbol
    /// that `import_type_from_module` registers.
    fn import_builtin_symbols(&mut self, module: &Module) {
        let Some(root) = module.symbols.first() else {
            return;
        };

        for child_id in root.children.values() {
            let Some(sym) = module.symbols.get(*child_id as usize) else {
                continue;
            };
            let SymbolKind::Function { func_id, address } = &sym.kind else {
                continue;
            };
            let Some(func) = module.functions.get(*func_id as usize) else {
                continue;
            };
            // Only import intrinsic functions (those are the ones we can actually
            // execute at runtime via InvokeHost).
            if func.intrinsic_name.is_none() {
                continue;
            }
            // Register the function in the main symbol table
            let new_func_id = self.symbol_table.add_function(func.clone());
            let new_symbol = crate::semantic::Symbol::new(
                sym.name.clone(),
                sym.qualified_name.clone(),
                SymbolKind::Function {
                    func_id: new_func_id,
                    address: *address,
                },
            );
            self.symbol_table.insert_symbol(new_symbol);
        }

        // Also expose the `builtin` module itself as a symbol so user code
        // can write `builtin.Range(0, n)` etc. without an explicit
        // `import builtin;` line. (Cross-module method calls on the
        // returned struct then dispatch through the existing
        // `resolve_external_method` path.)
        let module_id = self
            .symbol_table
            .register_module(InternedString::from("builtin"), 0);
        let module_symbol = crate::semantic::Symbol::new(
            InternedString::from("builtin"),
            InternedString::from("builtin"),
            SymbolKind::Module(module_id),
        );
        self.symbol_table.insert_symbol(module_symbol);

        // Auto-import public type aliases as bare-name shortcuts.
        // Eligibility:
        //   * `pub` (private types are not part of the prelude),
        //   * NOT marked `@builtin()` (those types use type-form syntax such
        //     as `[1, 2, 3]` / `"…"` and have no positional constructor),
        //   * no type parameters (generic types can't be referenced bare —
        //     `HashMap(...)` would need monomorphization at the alias site).
        //
        // The qualified `builtin.<Name>` form continues to work via the
        // module-symbol registered above.
        let mut type_map = std::collections::HashMap::new();
        let type_children: Vec<(InternedString, u32)> = root
            .children
            .iter()
            .filter_map(|(name, id)| {
                let sym = module.symbols.get(*id as usize)?;
                match sym.kind {
                    SymbolKind::Type(tid) => Some((name.clone(), tid)),
                    _ => None,
                }
            })
            .collect();

        for (short_name, type_id) in type_children {
            let Some(type_def) = module.types.get(type_id as usize) else {
                continue;
            };

            let (is_pub, attributes, has_type_params) = match type_def {
                TypeDefinition::Struct(s) => (
                    s.is_pub,
                    s.attributes.as_slice(),
                    !s.type_parameters.is_empty(),
                ),
                TypeDefinition::Enum(e) => (
                    e.is_pub,
                    e.attributes.as_slice(),
                    !e.type_parameters.is_empty(),
                ),
                TypeDefinition::Proto(p) => (p.is_pub, p.attributes.as_slice(), false),
            };
            if !is_pub || has_type_params {
                continue;
            }
            if attributes.iter().any(|a| a.name.name.as_str() == "builtin") {
                continue;
            }

            // If the short name is already in scope (e.g. another builtin
            // symbol of the same name, or a user pre-load), skip — avoid
            // shadowing whatever was registered first.
            if self
                .symbol_table
                .find_symbol_in_scope(short_name.as_str())
                .is_some()
            {
                continue;
            }

            let new_id = match self.import_type_from_module(module, type_id, &mut type_map) {
                Ok(id) => id,
                Err(_) => continue,
            };

            // Look up the qualified name we just materialised so the
            // bare-name alias points at the canonical entry.
            let qualified_name = match self.symbol_table.get_type_checked(new_id) {
                Some(TypeDefinition::Struct(s)) => s.qualified_name.clone(),
                Some(TypeDefinition::Enum(e)) => e.qualified_name.clone(),
                Some(TypeDefinition::Proto(p)) => p.qualified_name.clone(),
                None => continue,
            };

            let alias_symbol =
                crate::semantic::Symbol::new(short_name, qualified_name, SymbolKind::Type(new_id));
            self.symbol_table.insert_symbol(alias_symbol);
        }
    }

    /// Drop a module's cached compilation so the next `compile_module` rebuilds
    /// it (used when a new generic instantiation must be materialized in it).
    pub(super) fn compiled_module_cache_remove(&self, module_path: &InternedString) {
        self.compiled_module_cache.borrow_mut().remove(module_path);
    }

    /// Helper method to compile an imported module
    pub(super) fn compile_module(&mut self, module_path: &str, source: String) -> SaResult<Module> {
        // Cycle detection
        if self.compiling_modules.borrow().contains(module_path) {
            return Err(SemanticError::Other(format!(
                "Cyclic import detected: {}",
                module_path
            )));
        }
        if let Some(module) = self.compiled_module_cache.borrow().get(module_path) {
            return Ok(module.clone());
        }
        let module_key = InternedString::from(module_path);
        self.compiling_modules
            .borrow_mut()
            .insert(module_key.clone());

        // Parse the module source
        let mut lexer = crate::lexer::Lexer::new(source);
        let mut tokens = vec![];

        loop {
            let token = lexer.next_token();
            if token.token_type == crate::lexer::TokenType::EOF {
                break;
            } else {
                tokens.push(token);
            }
        }

        let mut parser = crate::parser::Parser::new(tokens);
        let statements = match parser.parse() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("DEBUG compile_module: parse error = {:?}", e);
                self.compiling_modules.borrow_mut().remove(module_path);
                return Err(SemanticError::Other(format!(
                    "Parse error in imported module: {:?}",
                    e
                )));
            }
        };

        // Create a new generator for the imported module with a cloned provider
        let mut module_gen = Generator::new_for_module(
            self.module_provider.clone_boxed(),
            InternedString::from(module_path),
            self.compiling_modules.clone(),
            self.compiled_module_cache.clone(),
            self.generic_requests.clone(),
            self.generic_type_requests.clone(),
        );
        let result = module_gen.generate(statements);
        self.compiling_modules.borrow_mut().remove(module_path);
        if let Ok(module) = &result {
            self.compiled_module_cache
                .borrow_mut()
                .insert(module_key, module.clone());
        }
        result
    }

    /// Create a new generator for compiling imported modules
    fn new_for_module(
        module_provider: Box<dyn crate::ModuleProvider>,
        module_path: InternedString,
        compiling_modules: Rc<RefCell<std::collections::HashSet<InternedString>>>,
        compiled_module_cache: Rc<RefCell<HashMap<InternedString, Module>>>,
        generic_requests: Rc<RefCell<HashMap<InternedString, Vec<xgeneric::GenericRequest>>>>,
        generic_type_requests: Rc<
            RefCell<HashMap<InternedString, Vec<xgeneric::GenericTypeRequest>>>,
        >,
    ) -> Self {
        // When compiling the builtin module itself, skip preloading builtins
        let is_builtin = *module_path == *"builtin";
        let mut generator = Generator {
            builder: ByteCodeBuilder::new(),
            symbol_table: SymbolTable::new(),
            local_scope: None,
            pending_monomorphizations: Vec::new(),
            module_provider,
            imported_modules: std::collections::HashMap::new(),
            compiling_modules,
            compiled_module_cache,
            _current_module_path: module_path.clone(),
            inline_functions: HashMap::new(),
            inline_substitutions: HashMap::new(),
            moved_variables: std::collections::HashSet::new(),
            moved_params: std::collections::HashSet::new(),
            loop_context_stack: Vec::new(),
            string_constants: Vec::new(),
            string_constant_ids: std::collections::HashMap::new(),
            current_self_type: None,
            active_type_bindings: std::collections::HashMap::new(),
            is_compiling_builtin: is_builtin,
            enclosing_type_params: Vec::new(),
            enclosing_type_param_bounds: Vec::new(),
            enclosing_return_types: Vec::new(),
            module_variables: Vec::new(),
            seen_foreign_type_tags: std::collections::HashMap::new(),
            sam_anon_counter: 0,
            for_in_counter: 0,
            compound_assign_counter: 0,
            pending_defaults: Vec::new(),
            default_thunk_counter: 0,
            default_thunk_symbols: std::collections::HashMap::new(),
            generic_requests,
            generic_type_requests,
            generic_instantiations: HashMap::new(),
            generic_alias_symbols: Vec::new(),
        };
        // Override root module metadata with this module_path
        if let Some(root) = generator.symbol_table.symbols.get_mut(0) {
            root.name = module_path.clone();
            root.qualified_name = module_path.clone();
            root.kind = crate::semantic::SymbolKind::Module(0);
        }
        if let Some(root_info) = generator.symbol_table.modules.get_mut(0) {
            root_info.path = module_path.clone();
        }
        generator
    }

    pub(super) fn generate_block(
        &mut self,
        statements: Vec<Statement>,
        variables: Vec<Variable>,
    ) -> SaResult<Type> {
        self.generate_block_with_expected(statements, variables, None)
    }

    fn generate_block_with_expected(
        &mut self,
        statements: Vec<Statement>,
        variables: Vec<Variable>,
        expected_tail: Option<&Type>,
    ) -> SaResult<Type> {
        self.local_scope.as_mut().unwrap().push_scope();
        for var in variables {
            self.local_scope
                .as_mut()
                .unwrap()
                .add_variable(var.name, var.ty, var.is_mutable)
                .unwrap();
        }

        let mut ty = Type::Primitive(PrimitiveType::Unit);

        // Normal block handling
        let statement_count = statements.len();
        for (index, statement) in statements.into_iter().enumerate() {
            ty = if index + 1 == statement_count {
                match statement {
                    Statement::Expression(expression) => {
                        self.generate_expression_with_expected_type(expression, expected_tail)?
                    }
                    other => self.generate_statement(other)?,
                }
            } else {
                self.generate_statement(statement)?
            };
        }

        let scoped_locals = self.local_scope.as_ref().unwrap().current_scope_variables();
        for index in scoped_locals {
            let ty = self.local_scope.as_ref().unwrap().get_variable_type(index);
            if self.type_contains_ref(&ty) {
                self.builder
                    .add_instruction(crate::bytecode::Instruction::ClearLocal(index));
            }
        }
        self.local_scope.as_mut().unwrap().pop_scope();

        Ok(ty)
    }

    /// Generate pattern matching code for a list of match arms.
    /// The scrutinee value should already be on the stack.

    /// Pass 1 helper: Register a function's name and signature in the symbol table
    /// without generating its body. This enables forward references.
    fn register_function_signature(&mut self, declaration: &FunctionDeclaration) -> SaResult<()> {
        let _ = declaration.is_pub;

        let qualified_name = self
            .symbol_table
            .get_new_symbol_qualified_name(&declaration.name.name);

        let own_type_param_names: Vec<InternedString> = declaration
            .type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();

        let own_type_param_bounds: Vec<Vec<InternedString>> = declaration
            .type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        let mut all_type_param_names = self.enclosing_type_params.clone();
        all_type_param_names.extend(own_type_param_names.clone());

        let mut all_type_param_bounds = self.enclosing_type_param_bounds.clone();
        all_type_param_bounds.extend(own_type_param_bounds);

        let is_generic = !all_type_param_names.is_empty();

        let (params, generic_param_types) = if is_generic {
            let params: Vec<Variable> = declaration
                .parameters
                .iter()
                .map(|arg| {
                    Ok(Variable {
                        name: arg.name.name.clone(),
                        ty: Type::Primitive(PrimitiveType::Unit),
                        is_mutable: false,
                    })
                })
                .collect::<SaResult<Vec<Variable>>>()?;

            let generic_types: Vec<crate::ast::Type> = declaration
                .parameters
                .iter()
                .map(|arg| arg.arg_type.clone())
                .collect();

            (params, Some(generic_types))
        } else {
            let params = declaration
                .parameters
                .iter()
                .map(|arg| {
                    self.get_semantic_type(&arg.arg_type).map(|ty| Variable {
                        name: arg.name.name.clone(),
                        ty,
                        is_mutable: false,
                    })
                })
                .collect::<SaResult<Vec<Variable>>>()?;
            (params, None)
        };

        let param_defaults: Vec<Option<Expression>> = declaration
            .parameters
            .iter()
            .map(|param| param.default_value.clone())
            .collect();

        if !is_generic {
            self.validate_parameter_defaults(&params, &declaration.parameters)?;
        }

        let (return_type, generic_return_type) = if is_generic {
            let generic_ret = declaration.return_type.clone();
            (Type::Primitive(PrimitiveType::Unit), generic_ret)
        } else {
            let ret_type = if let Some(ret) = &declaration.return_type {
                self.get_semantic_type(ret)?
            } else {
                Type::Primitive(PrimitiveType::Unit)
            };

            if self.type_contains_ref(&ret_type) {
                return Err(SemanticError::Other(
                    "Functions cannot return non-escapable ref types".to_string(),
                ));
            }

            (ret_type, None)
        };

        let intrinsic_name = Self::validate_intrinsic_name(&declaration.attributes)?;
        let is_associated_value = declaration
            .attributes
            .iter()
            .any(|attribute| attribute.name.name == "$associated_value");

        let ty = Function {
            qualified_name: qualified_name.clone(),
            is_pub: declaration.is_pub,
            is_associated_value,
            params: params.iter().map(|var| var.ty.clone()).collect(),
            param_names: params.iter().map(|var| var.name.clone()).collect(),
            param_defaults: param_defaults.clone(),
            param_default_thunks: Vec::new(),
            return_type: return_type.clone(),
            attributes: declaration.attributes.clone(),
            intrinsic_name: intrinsic_name.clone(),
            type_parameters: all_type_param_names.clone(),
            type_param_bounds: all_type_param_bounds.clone(),
            generic_param_types,
            generic_return_type,
            generic_body: if is_generic {
                Some(declaration.body.clone())
            } else {
                None
            },
            monomorphization: None,
        };

        let func_id = self.symbol_table.add_function(ty);
        if !is_generic
            && intrinsic_name.is_none()
            && declaration.body.len() == 1
            && params
                .iter()
                .all(|param| param.ty.is_copy_treated(&self.symbol_table))
            && let [
                Statement::Return {
                    expression: Some(expression),
                    ..
                },
            ] = declaration.body.as_slice()
            && inlineable_expression(expression)
        {
            self.inline_functions.insert(
                func_id,
                InlineFunction {
                    param_names: params.iter().map(|param| param.name.clone()).collect(),
                    expression: *expression.clone(),
                },
            );
        }
        self.reserve_parameter_default_thunks(func_id, &declaration.parameters)?;

        // Use a placeholder address; will be patched in generate_function_body
        let symbol = Symbol::new(
            declaration.name.name.clone(),
            qualified_name,
            SymbolKind::Function {
                func_id,
                address: 0, // placeholder — patched in pass 2
            },
        );

        self.symbol_table.push_symbol(symbol);
        self.symbol_table.pop_symbol();

        Ok(())
    }

    /// Pass 2 helper: Generate the body of a previously registered function.
    fn generate_function_body(&mut self, declaration: FunctionDeclaration) -> SaResult<()> {
        let own_type_param_names: Vec<InternedString> = declaration
            .type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();
        let mut all_type_param_names = self.enclosing_type_params.clone();
        all_type_param_names.extend(own_type_param_names);
        let is_generic = !all_type_param_names.is_empty();

        // Generic functions defer body generation to monomorphization
        if is_generic {
            return Ok(());
        }

        // Find the symbol we registered in pass 1
        let symbol_id = self
            .symbol_table
            .find_symbol(&declaration.name.name)
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: declaration.name.name.to_string(),
                pos: Some(SourcePos {
                    line: declaration.name.line,
                    col: declaration.name.col,
                    module: Some(self._current_module_path.to_string()),
                }),
            })?;

        // Patch the address to where we are now in the bytecode
        let address = self.builder.next_address();
        if let Some(sym) = self.symbol_table.symbols.get_mut(symbol_id as usize)
            && let SymbolKind::Function {
                address: ref mut func_addr,
                ..
            } = sym.kind
        {
            *func_addr = address;
        }

        // Resolve params for body generation
        let params = declaration
            .parameters
            .iter()
            .map(|arg| {
                self.get_semantic_type(&arg.arg_type).map(|ty| Variable {
                    name: arg.name.name.clone(),
                    ty,
                    is_mutable: false,
                })
            })
            .collect::<SaResult<Vec<Variable>>>()?;

        let return_type = if let Some(ret) = &declaration.return_type {
            self.get_semantic_type(ret)?
        } else {
            Type::Primitive(PrimitiveType::Unit)
        };

        let intrinsic_name = Self::validate_intrinsic_name(&declaration.attributes)?;

        // Push the symbol onto the chain for body generation
        self.symbol_table.push_existing_symbol(symbol_id);

        self.clear_moved_variables();
        self.local_scope = Some(LocalSymbolScope::new(params.clone()));

        let prev_self_type = self.current_self_type.clone();
        if self.symbol_table.symbol_chain.len() >= 2 {
            let parent_symbol_id =
                self.symbol_table.symbol_chain[self.symbol_table.symbol_chain.len() - 2];
            if let Some(parent_symbol) = self.symbol_table.symbols.get(parent_symbol_id as usize) {
                self.current_self_type = match &parent_symbol.kind {
                    SymbolKind::Type(type_id) => {
                        match &self.symbol_table.types[*type_id as usize] {
                            TypeDefinition::Struct(_) => Some(Type::Struct(*type_id)),
                            TypeDefinition::Enum(_) => Some(Type::Enum(*type_id)),
                            TypeDefinition::Proto(_) => None,
                        }
                    }
                    _ => None,
                };
            }
        }

        let body_diverges = block_diverges(&declaration.body);
        let block_result = if let Some(ref intrinsic_fn_name) = intrinsic_name {
            let host_fn_name_idx = self.add_string_constant(intrinsic_fn_name);
            self.builder.call_host_function(host_fn_name_idx);
            Ok(return_type.clone())
        } else {
            self.enclosing_return_types.push(return_type.clone());
            let result =
                self.generate_block_with_expected(declaration.body, vec![], Some(&return_type));
            self.enclosing_return_types.pop();
            result
        };

        self.current_self_type = prev_self_type;
        self.local_scope = None;
        self.symbol_table.pop_symbol();

        let block_type = block_result?;
        if intrinsic_name.is_none() && !body_diverges {
            let pos = Some(SourcePos {
                line: declaration.name.line,
                col: declaration.name.col,
                module: Some(self._current_module_path.to_string()),
            });
            self.coerce_implicit_return(&block_type, &return_type, pos)?;
        }

        self.builder.ret();

        Ok(())
    }

    pub(super) fn process_function_declaration(
        &mut self,
        declaration: FunctionDeclaration,
    ) -> SaResult<()> {
        // TODO: Store declaration.is_pub for module visibility checking
        let _ = declaration.is_pub;
        let function_line = declaration.name.line;
        let function_col = declaration.name.col;

        let qualified_name = self
            .symbol_table
            .get_new_symbol_qualified_name(&declaration.name.name);

        // Extract type parameter names from the function itself
        let own_type_param_names: Vec<InternedString> = declaration
            .type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();

        let own_type_param_bounds: Vec<Vec<InternedString>> = declaration
            .type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        // Combine with enclosing type params (from generic struct/enum)
        // Enclosing params come first as they are "outer" type parameters
        let mut all_type_param_names = self.enclosing_type_params.clone();
        all_type_param_names.extend(own_type_param_names.clone());

        let mut all_type_param_bounds = self.enclosing_type_param_bounds.clone();
        all_type_param_bounds.extend(own_type_param_bounds);

        // A function needs deferred type resolution if it has its own type params
        // or if it's inside a generic struct/enum (has enclosing type params)
        let is_generic = !all_type_param_names.is_empty();

        // For generic functions, store parsed parameter types; for non-generic, resolve them
        let (params, generic_param_types) = if is_generic {
            // For generic functions, store placeholder types and keep parsed types
            let params: Vec<Variable> = declaration
                .parameters
                .iter()
                .map(|arg| {
                    Ok(Variable {
                        name: arg.name.name.clone(),
                        ty: Type::Primitive(PrimitiveType::Unit), // Placeholder
                        is_mutable: false,                        // Parameters are immutable
                    })
                })
                .collect::<SaResult<Vec<Variable>>>()?;

            let generic_types: Vec<crate::ast::Type> = declaration
                .parameters
                .iter()
                .map(|arg| arg.arg_type.clone())
                .collect();

            (params, Some(generic_types))
        } else {
            // For non-generic functions, resolve types normally
            let params = declaration
                .parameters
                .iter()
                .map(|arg| {
                    self.get_semantic_type(&arg.arg_type).map(|ty| Variable {
                        name: arg.name.name.clone(),
                        ty,
                        is_mutable: false, // Parameters are immutable
                    })
                })
                .collect::<SaResult<Vec<Variable>>>()?;
            (params, None)
        };

        // Collect default expressions (AST expressions) for each parameter
        let param_defaults: Vec<Option<Expression>> = declaration
            .parameters
            .iter()
            .map(|param| param.default_value.clone())
            .collect();

        if !is_generic {
            self.validate_parameter_defaults(&params, &declaration.parameters)?;
        }

        let (return_type, generic_return_type) = if is_generic {
            // For generic functions, store placeholder and keep parsed type
            let generic_ret = declaration.return_type.clone();
            (Type::Primitive(PrimitiveType::Unit), generic_ret)
        } else {
            let ret_type = if let Some(ret) = declaration.return_type {
                self.get_semantic_type(&ret)?
            } else {
                Type::Primitive(PrimitiveType::Unit)
            };

            if self.type_contains_ref(&ret_type) {
                return Err(SemanticError::Other(
                    "Functions cannot return non-escapable ref types".to_string(),
                ));
            }

            (ret_type, None)
        };

        let intrinsic_name = Self::validate_intrinsic_name(&declaration.attributes)?;
        let is_associated_value = declaration
            .attributes
            .iter()
            .any(|attribute| attribute.name.name == "$associated_value");

        let ty = Function {
            qualified_name: qualified_name.clone(),
            is_pub: declaration.is_pub,
            is_associated_value,
            params: params.iter().map(|var| var.ty.clone()).collect(),
            param_names: params.iter().map(|var| var.name.clone()).collect(),
            param_defaults: param_defaults.clone(),
            param_default_thunks: Vec::new(),
            return_type: return_type.clone(),
            attributes: declaration.attributes.clone(),
            intrinsic_name: intrinsic_name.clone(),
            type_parameters: all_type_param_names.clone(),
            type_param_bounds: all_type_param_bounds,
            generic_param_types,
            generic_return_type,
            generic_body: if is_generic {
                Some(declaration.body.clone())
            } else {
                None
            },
            monomorphization: None, // This is the generic definition, not a monomorphization
        };

        let func_id = self.symbol_table.add_function(ty);
        self.reserve_parameter_default_thunks(func_id, &declaration.parameters)?;

        // For generic functions, use placeholder address (no bytecode generated)
        // For non-generic functions, capture the address where body generation will start
        let symbol = Symbol::new(
            declaration.name.name,
            qualified_name,
            SymbolKind::Function {
                func_id,
                address: self.builder.next_address(),
            },
        );

        self.symbol_table.push_symbol(symbol);

        // Only generate function body for non-generic functions
        // Generic functions will be monomorphized when called
        if !is_generic {
            self.clear_moved_variables(); // Clear moved variables when entering new function
            self.local_scope = Some(LocalSymbolScope::new(params.clone()));

            // Set current_self_type if this is a method inside a type/struct/enum
            // The current symbol is the function itself, so we need to look at its parent
            let prev_self_type = self.current_self_type.clone();
            if self.symbol_table.symbol_chain.len() >= 2 {
                // Get the parent symbol (not the current function symbol)
                let parent_symbol_id =
                    self.symbol_table.symbol_chain[self.symbol_table.symbol_chain.len() - 2];
                if let Some(parent_symbol) =
                    self.symbol_table.symbols.get(parent_symbol_id as usize)
                {
                    self.current_self_type = match &parent_symbol.kind {
                        SymbolKind::Type(type_id) => {
                            match &self.symbol_table.types[*type_id as usize] {
                                TypeDefinition::Struct(_) => Some(Type::Struct(*type_id)),
                                TypeDefinition::Enum(_) => Some(Type::Enum(*type_id)),
                                TypeDefinition::Proto(_) => None,
                            }
                        }
                        _ => None,
                    };
                }
            }

            // For intrinsic functions, generate a call_host_function instead of the body
            let body_diverges = block_diverges(&declaration.body);
            let block_result = if let Some(ref intrinsic_fn_name) = intrinsic_name {
                // Emit call_host_function with the intrinsic name
                let host_fn_name_idx = self.add_string_constant(intrinsic_fn_name);
                self.builder.call_host_function(host_fn_name_idx);
                Ok(return_type.clone())
            } else {
                self.enclosing_return_types.push(return_type.clone());
                let result =
                    self.generate_block_with_expected(declaration.body, vec![], Some(&return_type));
                self.enclosing_return_types.pop();
                result
            };

            // Restore previous self_type
            self.current_self_type = prev_self_type;
            self.local_scope = None;

            let body_check_result = block_result.and_then(|block_type| {
                if intrinsic_name.is_none() && !body_diverges && block_type != return_type {
                    Err(SemanticError::TypeMismatch {
                        lhs: format!("declared return type {}", self.type_to_string(&return_type)),
                        rhs: format!(
                            "implicit return value of type {}",
                            self.type_to_string(&block_type)
                        ),
                        pos: Some(SourcePos {
                            line: function_line,
                            col: function_col,
                            module: Some(self._current_module_path.to_string()),
                        }),
                    })
                } else {
                    Ok(())
                }
            });
            if let Err(err) = body_check_result {
                self.symbol_table.pop_symbol();
                return Err(err);
            }

            // Always emit Ret so unit-returning functions don't fall-through into subsequent code.
            // The VM `Ret` handler is responsible for popping the frame even if there's no value.
            self.builder.ret();
        }

        self.symbol_table.pop_symbol();

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::errors::{Proto7Error, SemanticError};

    fn assert_compile_ok(source: &str) {
        crate::compile(source.to_string()).unwrap();
    }

    fn assert_type_mismatch(source: &str) {
        let err = crate::compile(source.to_string()).unwrap_err();
        assert!(
            matches!(
                err,
                Proto7Error::SemanticError(SemanticError::TypeMismatch { .. })
            ),
            "expected TypeMismatch, got {err:?}"
        );
    }

    #[test]
    fn strict_return_allows_matching_implicit_return() {
        assert_compile_ok(r#"fn foo() -> int { 42 }"#);
    }

    #[test]
    fn strict_return_allows_matching_explicit_return() {
        assert_compile_ok(r#"fn foo() -> int { return 42; }"#);
    }

    #[test]
    fn strict_return_allows_bare_return_in_unit_function() {
        assert_compile_ok(r#"fn foo() { return; }"#);
    }

    #[test]
    fn strict_return_allows_empty_unit_function() {
        assert_compile_ok(r#"fn foo() { }"#);
    }

    #[test]
    fn strict_return_rejects_value_return_in_omitted_return_type_function() {
        assert_type_mismatch(r#"fn foo() { return 42; }"#);
    }

    #[test]
    fn strict_return_rejects_explicit_return_type_mismatch() {
        assert_type_mismatch(r#"fn foo() -> int { return "bar"; }"#);
    }

    #[test]
    fn strict_return_rejects_implicit_return_type_mismatch() {
        assert_type_mismatch(r#"fn foo() -> int { "bar" }"#);
    }

    #[test]
    fn strict_return_rejects_bare_return_in_non_unit_function() {
        assert_type_mismatch(r#"fn foo() -> int { return; }"#);
    }
}
