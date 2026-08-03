//! Default-value **thunks**.
//!
//! A parameter/field default is written in the module that *declares* it, but
//! it is evaluated at every call site — including call sites in other modules.
//! Storing the default as a raw AST fragment and splicing it into the caller
//! meant it was name-resolved in the **caller's** scope, so anything that named
//! a symbol (a module-level `let`, an associated constant, a constructor call)
//! failed to resolve there (`specs/language-gaps.md` #25).
//!
//! Instead, each default is compiled once, in its defining module, into a
//! synthetic zero-argument function registered at that module's root scope.
//! Call sites emit a `Call` (same module) or a `CallExternal` (cross module) to
//! that thunk. Because thunks are ordinary functions they are also reachable
//! after serialization, which the `#[serde(skip)]` AST never was.
//!
//! The symbol is reserved when the declaration is processed (so call sites can
//! reference it immediately), but the **body** is compiled in **pass 1c**,
//! after module-level bindings are registered (pass 1a-bis) and after every
//! struct/enum method signature is registered (pass 1b-method-sigs). That is
//! what lets a default name a module-level constant or an associated constant
//! regardless of declaration order.

use crate::ast::Expression;
use crate::errors::{SemanticError, SourcePos};
use crate::intern::InternedString;
use crate::semantic::{
    Function, FunctionId, LocalSymbolScope, Symbol, SymbolKind, Type, TypeDefinition, TypeId,
};

use super::{Generator, SaResult};

/// Which declaration a deferred default belongs to.
#[derive(Debug, Clone, Copy)]
pub(super) enum DefaultOwner {
    /// `param_default_thunks[index]` of this function.
    FunctionParam(FunctionId),
    /// `field_default_thunks[index]` of this struct.
    StructField(TypeId),
}

/// A default expression whose thunk symbol is reserved but whose body has not
/// been compiled yet.
pub(in crate::bytecode) struct PendingDefault {
    expression: Expression,
    expected_type: Type,
    /// Human-readable description used in the type-mismatch diagnostic,
    /// e.g. `parameter 'color'`.
    context: String,
    pos: Option<SourcePos>,
    /// Symbol scope to re-enter while generating the thunk body — the enclosing
    /// type's symbol for a method-parameter default, `None` at module level.
    scope_symbol_id: Option<u32>,
    symbol_id: u32,
}

/// Where a call site should look for a default's thunk.
#[derive(Debug, Clone)]
pub(crate) struct DefaultThunkRef {
    /// Module that declares the default; `None` means the current module.
    pub(crate) module_path: Option<InternedString>,
    /// Root-scope symbol name of the thunk.
    pub(crate) name: InternedString,
}

impl Generator {
    /// Reserve a thunk for one default and record its name on the owning
    /// declaration. The body is compiled later by `generate_default_thunks`.
    pub(super) fn reserve_default_thunk(
        &mut self,
        owner: DefaultOwner,
        index: usize,
        expression: Expression,
        expected_type: Type,
        context: String,
        pos: Option<SourcePos>,
    ) -> SaResult<()> {
        if self.type_contains_ref(&expected_type) {
            return Err(SemanticError::Other(format!(
                "{} cannot have a default value: '{}' is a non-escapable ref type",
                context,
                self.type_to_string(&expected_type)
            )));
        }

        let thunk_name = self.next_default_thunk_name(owner, index);
        let scope_symbol_id = self.enclosing_type_symbol_id();

        let thunk_func_id = self.symbol_table.add_function(Function {
            qualified_name: thunk_name.clone(),
            is_pub: true,
            is_associated_value: false,
            params: Vec::new(),
            param_names: Vec::new(),
            param_defaults: Vec::new(),
            param_default_thunks: Vec::new(),
            return_type: expected_type.clone(),
            attributes: Vec::new(),
            intrinsic_name: None,
            type_parameters: Vec::new(),
            type_param_bounds: Vec::new(),
            generic_param_types: None,
            generic_return_type: None,
            generic_body: None,
            monomorphization: None,
        });

        let symbol_id = self.symbol_table.insert_symbol_at_root(Symbol::new(
            thunk_name.clone(),
            thunk_name.clone(),
            SymbolKind::Function {
                func_id: thunk_func_id,
                address: 0, // patched when the body is compiled
            },
        ));
        self.default_thunk_symbols
            .insert(thunk_name.clone(), symbol_id);

        match owner {
            DefaultOwner::FunctionParam(func_id) => {
                let function = self.symbol_table.get_function_mut(func_id);
                if function.param_default_thunks.len() <= index {
                    function.param_default_thunks.resize(index + 1, None);
                }
                function.param_default_thunks[index] = Some(thunk_name);
            }
            DefaultOwner::StructField(type_id) => {
                if let TypeDefinition::Struct(s) = self.symbol_table.get_type_mut(type_id) {
                    if s.field_default_thunks.len() <= index {
                        s.field_default_thunks.resize(index + 1, None);
                    }
                    s.field_default_thunks[index] = Some(thunk_name);
                }
            }
        }

        self.pending_defaults.push(PendingDefault {
            expression,
            expected_type,
            context,
            pos,
            scope_symbol_id,
            symbol_id,
        });

        Ok(())
    }

    /// Reserve thunks for every default on a just-registered function's
    /// parameter list. Generic functions are skipped: their parameter types are
    /// placeholders until monomorphization, which reserves its own thunks.
    pub(super) fn reserve_parameter_default_thunks(
        &mut self,
        func_id: FunctionId,
        declarations: &[crate::ast::Parameter],
    ) -> SaResult<()> {
        let function = self.symbol_table.get_function(func_id);
        if !function.type_parameters.is_empty() {
            return Ok(());
        }
        let param_types = function.params.clone();

        for (index, declaration) in declarations.iter().enumerate() {
            let Some(default_expr) = &declaration.default_value else {
                continue;
            };
            let Some(expected_type) = param_types.get(index).cloned() else {
                continue;
            };
            self.reserve_default_thunk(
                DefaultOwner::FunctionParam(func_id),
                index,
                default_expr.clone(),
                expected_type,
                format!("parameter '{}'", declaration.name.name),
                declaration.name.pos(),
            )?;
        }

        Ok(())
    }

    /// The nearest enclosing symbol that denotes a type, so a method-parameter
    /// default can be re-generated inside its type's scope.
    fn enclosing_type_symbol_id(&self) -> Option<u32> {
        for symbol_id in self.symbol_table.symbol_chain.iter().rev() {
            let Some(symbol) = self.symbol_table.get_symbol(*symbol_id) else {
                continue;
            };
            if matches!(symbol.kind, SymbolKind::Type(_)) {
                return Some(*symbol_id);
            }
        }
        None
    }

    /// Pass 1c: compile the body of every reserved-but-uncompiled thunk.
    pub(super) fn generate_default_thunks(&mut self) -> SaResult<()> {
        // Draining in a loop rather than a single `take` because compiling a
        // thunk body may monomorphize a generic, which can reserve more thunks.
        while !self.pending_defaults.is_empty() {
            for pending in std::mem::take(&mut self.pending_defaults) {
                self.compile_default_thunk(pending)?;
            }
        }
        Ok(())
    }

    /// `$default$<n>$<owner>$<index>`. `$` cannot appear in a p7 identifier, so
    /// a thunk can never collide with a user symbol, and the counter keeps the
    /// name unique and deterministic for a given source.
    fn next_default_thunk_name(&mut self, owner: DefaultOwner, index: usize) -> InternedString {
        let n = self.default_thunk_counter;
        self.default_thunk_counter += 1;

        let owner_name = match owner {
            DefaultOwner::FunctionParam(func_id) => self
                .symbol_table
                .get_function(func_id)
                .qualified_name
                .clone(),
            DefaultOwner::StructField(type_id) => match self.symbol_table.get_type(type_id) {
                TypeDefinition::Struct(s) => s.qualified_name.clone(),
                _ => InternedString::from("?"),
            },
        };

        // `.` must not appear: `resolve_external_symbol_id` splits an external
        // symbol name on the first `.` to reach a `Type.method`.
        let owner_name = owner_name.replace('.', "_");

        InternedString::from(format!("$default${}${}${}", n, owner_name, index))
    }

    fn compile_default_thunk(&mut self, pending: PendingDefault) -> SaResult<()> {
        let PendingDefault {
            expression,
            expected_type,
            context,
            pos,
            scope_symbol_id,
            symbol_id,
        } = pending;

        let address = self.builder.next_address();
        if let Some(sym) = self.symbol_table.symbols.get_mut(symbol_id as usize)
            && let SymbolKind::Function {
                address: ref mut func_addr,
                ..
            } = sym.kind
        {
            *func_addr = address;
        }

        let saved_local_scope = self.local_scope.take();
        let saved_moved_variables = std::mem::take(&mut self.moved_variables);
        let saved_moved_params = std::mem::take(&mut self.moved_params);
        let saved_self_type = self.current_self_type.take();

        if let Some(scope_id) = scope_symbol_id {
            self.symbol_table.push_existing_symbol(scope_id);
            if let Some(SymbolKind::Type(type_id)) = self
                .symbol_table
                .get_symbol(scope_id)
                .map(|s| s.kind.clone())
            {
                self.current_self_type = match self.symbol_table.get_type(type_id) {
                    TypeDefinition::Struct(_) => Some(Type::Struct(type_id)),
                    TypeDefinition::Enum(_) => Some(Type::Enum(type_id)),
                    TypeDefinition::Proto(_) => None,
                };
            }
        }

        // Defaults are evaluated with no parameters in scope, matching the
        // language rule that a default may not reference other parameters.
        self.local_scope = Some(LocalSymbolScope::new(Vec::new()));
        let result = self.generate_expression_with_expected_type(expression, Some(&expected_type));

        if scope_symbol_id.is_some() {
            self.symbol_table.pop_symbol();
        }
        self.local_scope = saved_local_scope;
        self.moved_variables = saved_moved_variables;
        self.moved_params = saved_moved_params;
        self.current_self_type = saved_self_type;

        let inferred_type = result?;
        if !self.types_compatible(&inferred_type, &expected_type) {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("{} default type {}", context, inferred_type.to_string()),
                rhs: format!("expected {}", expected_type.to_string()),
                pos,
            });
        }
        self.coerce_implicit_return(&inferred_type, &expected_type, pos)?;
        self.builder.ret();

        Ok(())
    }

    /// Emit the call that materializes a default at a call site.
    pub(super) fn emit_default_thunk_call(&mut self, thunk: &DefaultThunkRef) -> SaResult<()> {
        let is_external = thunk
            .module_path
            .as_ref()
            .is_some_and(|path| *path != self._current_module_path);

        if is_external {
            let module_path = thunk.module_path.as_ref().unwrap().clone();
            let module_path_idx = self.add_string_constant(&module_path);
            let symbol_name_idx = self.add_string_constant(&thunk.name);
            self.builder.call_external(module_path_idx, symbol_name_idx);
            return Ok(());
        }

        let symbol_id = self
            .default_thunk_symbols
            .get(&thunk.name)
            .copied()
            .or_else(|| {
                self.symbol_table
                    .symbols
                    .first()
                    .and_then(|root| root.children.get(&thunk.name).copied())
            })
            .ok_or_else(|| {
                SemanticError::Other(format!(
                    "Default-value thunk '{}' not found in the current module",
                    thunk.name
                ))
            })?;

        self.builder.call(symbol_id);
        Ok(())
    }
}
