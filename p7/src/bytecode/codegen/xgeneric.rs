//! Cross-module generic instantiation.
//!
//! A generic function's body names symbols from the module that *declares* it,
//! so monomorphizing it in the importer's scope would fail exactly the way
//! default-value expressions used to (`specs/language-gaps.md` #25). Before
//! this, none of the three cross-module call paths looked at
//! `type_parameters` at all, so any generic reached through an `import` either
//! failed to parse (`lib.f<int>(x)`) or mis-typed against the placeholder
//! parameter types (`lib.f(x)`).
//!
//! Instead the importer *requests* an instantiation from the defining module:
//! the request is recorded in a registry shared by every generator in the
//! compilation, the defining module is recompiled with the accumulated request
//! set, and the resulting monomorphized function is exported under a root-scope
//! name that the call site reaches with `CallExternal`.
//!
//! Recompilation only ever appends symbols/functions/types, so ids already
//! mapped into an importer stay valid. To keep every embedded copy of a module
//! current, `generate` rebuilds `Module::imported_modules` from the shared
//! compiled-module cache at the end of compilation.

use crate::ast::Type as ParsedType;
use crate::errors::{SemanticError, SourcePos};
use crate::intern::InternedString;
use crate::semantic::{SymbolKind, Type};

use super::{Generator, Module, SaResult};

/// One instantiation an importer needs from a module.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::bytecode) struct GenericRequest {
    /// Type that owns the generic, for a generic method; `None` for a
    /// top-level generic function.
    pub(super) owner_type: Option<InternedString>,
    pub(super) func_name: InternedString,
    /// Type arguments rendered in the *defining* module's namespace.
    pub(super) type_args: Vec<ParsedType>,
    /// `identity<int>` / `Holder.pick<int>` — stable across recompiles because
    /// it is built from the parsed types, not from module-local type ids.
    pub(super) key: String,
}

impl GenericRequest {
    pub(super) fn make_key(
        owner_type: Option<&InternedString>,
        func_name: &InternedString,
        type_args: &[ParsedType],
    ) -> String {
        let args = type_args
            .iter()
            .map(|t| t.get_name())
            .collect::<Vec<_>>()
            .join(", ");
        match owner_type {
            Some(owner) => format!("{}.{}<{}>", owner, func_name, args),
            None => format!("{}<{}>", func_name, args),
        }
    }
}

impl Generator {
    /// Ensure `module_path` exports an instantiation of `func_name` at
    /// `type_args`, recompiling it if this is a new request. Returns the
    /// root-scope symbol name of the monomorphized function.
    pub(super) fn request_external_instantiation(
        &mut self,
        module_path: &InternedString,
        owner_type: Option<InternedString>,
        func_name: &InternedString,
        type_args: &[Type],
        line: usize,
        col: usize,
    ) -> SaResult<InternedString> {
        let parsed_args: Vec<ParsedType> = type_args
            .iter()
            .map(|ty| self.type_to_parsed_type(ty))
            .collect();
        let key = GenericRequest::make_key(owner_type.as_ref(), func_name, &parsed_args);

        if let Some(module) = self.imported_modules.get(module_path)
            && let Some(name) = module.generic_instantiations.get(&key)
        {
            return Ok(InternedString::from(name.as_str()));
        }

        if self.compiling_modules.borrow().contains(module_path) {
            return Err(SemanticError::Other(format!(
                "Cannot instantiate '{}' from '{}' while that module is still being compiled (cyclic generic instantiation)",
                key, module_path
            )));
        }

        {
            let mut registry = self.generic_requests.borrow_mut();
            let entry = registry.entry(module_path.clone()).or_default();
            if !entry.iter().any(|r| r.key == key) {
                entry.push(GenericRequest {
                    owner_type,
                    func_name: func_name.clone(),
                    type_args: parsed_args,
                    key: key.clone(),
                });
            }
        }

        let source = self
            .module_provider
            .load_module(module_path)
            .ok_or_else(|| {
                SemanticError::Other(format!(
                    "Module '{}' not found while instantiating '{}'",
                    module_path, key
                ))
            })?;

        self.compiled_module_cache_remove(module_path);
        let recompiled = self.compile_module(module_path, source)?;
        let symbol_name = recompiled
            .generic_instantiations
            .get(&key)
            .cloned()
            .ok_or_else(|| SemanticError::TypeMismatch {
                lhs: format!("generic '{}' in module '{}'", key, module_path),
                rhs: "could not be instantiated".to_string(),
                pos: SourcePos::at(line, col),
            })?;
        self.imported_modules
            .insert(module_path.clone(), recompiled);

        Ok(InternedString::from(symbol_name.as_str()))
    }

    /// Fulfil every instantiation requested of the module currently being
    /// compiled. Runs after function bodies so the generic declarations and
    /// everything they reference are registered.
    pub(super) fn fulfil_generic_requests(&mut self) -> SaResult<()> {
        let requests = self
            .generic_requests
            .borrow()
            .get(&self._current_module_path)
            .cloned()
            .unwrap_or_default();

        for request in requests {
            let func_id = self.resolve_requested_generic(&request)?;

            // A generic *method* must be monomorphized inside its type's scope
            // so `Self` (and the type's own type parameters) resolve.
            let owner_symbol_id = match &request.owner_type {
                Some(owner) => self
                    .symbol_table
                    .symbols
                    .first()
                    .and_then(|root| root.children.get(owner).copied()),
                None => None,
            };
            let saved_self_type = self.current_self_type.take();
            if let Some(scope_id) = owner_symbol_id {
                self.symbol_table.push_existing_symbol(scope_id);
                if let Some(SymbolKind::Type(type_id)) = self
                    .symbol_table
                    .get_symbol(scope_id)
                    .map(|s| s.kind.clone())
                {
                    self.current_self_type = match self.symbol_table.get_type(type_id) {
                        crate::semantic::TypeDefinition::Struct(_) => Some(Type::Struct(type_id)),
                        crate::semantic::TypeDefinition::Enum(_) => Some(Type::Enum(type_id)),
                        crate::semantic::TypeDefinition::Proto(_) => None,
                    };
                }
            }

            let result = (|this: &mut Self| -> SaResult<u32> {
                let mut type_args = Vec::with_capacity(request.type_args.len());
                for parsed in &request.type_args {
                    type_args.push(this.get_semantic_type(parsed)?);
                }

                let (_addr, _mono_func_id, symbol_id) = this.monomorphize_function(
                    func_id,
                    type_args,
                    &request.func_name,
                    super::SYNTHETIC_LINE,
                    super::SYNTHETIC_COL,
                )?;
                Ok(symbol_id)
            })(self);

            if owner_symbol_id.is_some() {
                self.symbol_table.pop_symbol();
            }
            self.current_self_type = saved_self_type;
            let symbol_id = result?;

            // `monomorphize_function` registers the mangled symbol in whatever
            // scope is current; export it under a stable root-scope alias so
            // `CallExternal` can find it by name.
            let alias_name = InternedString::from(format!("$generic${}", request.key));
            let alias_id = self.alias_symbol_at_root(symbol_id, &alias_name)?;
            self.generic_alias_symbols.push((symbol_id, alias_id));

            self.generic_instantiations
                .insert(request.key.clone(), alias_name.to_string());
        }

        Ok(())
    }

    /// Copy the address of each monomorphized symbol onto its root-scope alias
    /// once the body has been generated and the address patched.
    pub(super) fn patch_generic_aliases(&mut self) {
        for (origin_id, alias_id) in std::mem::take(&mut self.generic_alias_symbols) {
            let Some(SymbolKind::Function { func_id, address }) = self
                .symbol_table
                .symbols
                .get(origin_id as usize)
                .map(|s| s.kind.clone())
            else {
                continue;
            };
            if let Some(alias) = self.symbol_table.symbols.get_mut(alias_id as usize) {
                alias.kind = SymbolKind::Function { func_id, address };
            }
        }
    }

    fn alias_symbol_at_root(
        &mut self,
        symbol_id: u32,
        alias_name: &InternedString,
    ) -> SaResult<u32> {
        let kind = self
            .symbol_table
            .symbols
            .get(symbol_id as usize)
            .map(|s| s.kind.clone())
            .ok_or_else(|| {
                SemanticError::Other(format!("Invalid monomorphized symbol id {}", symbol_id))
            })?;

        Ok(self
            .symbol_table
            .insert_symbol_at_root(crate::semantic::Symbol::new(
                alias_name.clone(),
                alias_name.clone(),
                kind,
            )))
    }

    fn resolve_requested_generic(&self, request: &GenericRequest) -> SaResult<u32> {
        let root = self.symbol_table.symbols.first().ok_or_else(|| {
            SemanticError::Other(format!(
                "Module '{}' has no root symbol",
                self._current_module_path
            ))
        })?;

        let symbol = match &request.owner_type {
            Some(owner) => {
                let type_symbol_id =
                    root.children
                        .get(owner)
                        .ok_or_else(|| SemanticError::FunctionNotFound {
                            name: format!("{}.{}", owner, request.func_name),
                            pos: None,
                        })?;
                let type_symbol =
                    self.symbol_table
                        .get_symbol(*type_symbol_id)
                        .ok_or_else(|| {
                            SemanticError::Other(format!("Invalid symbol id {}", type_symbol_id))
                        })?;
                let method_id = type_symbol
                    .children
                    .get(&request.func_name)
                    .ok_or_else(|| SemanticError::FunctionNotFound {
                        name: format!("{}.{}", owner, request.func_name),
                        pos: None,
                    })?;
                self.symbol_table.get_symbol(*method_id)
            }
            None => root
                .children
                .get(&request.func_name)
                .and_then(|id| self.symbol_table.get_symbol(*id)),
        };

        match symbol.map(|s| s.kind.clone()) {
            Some(SymbolKind::Function { func_id, .. }) => Ok(func_id),
            _ => Err(SemanticError::FunctionNotFound {
                name: request.key.clone(),
                pos: None,
            }),
        }
    }
}

/// Look up the module member named `field` in `module`, returning its
/// `FunctionId` when it is a function.
pub(super) fn module_member_func_id(module: &Module, field: &str) -> Option<u32> {
    let root = module.symbols.first()?;
    let symbol_id = root.children.get(field)?;
    match module.symbols.get(*symbol_id as usize)?.kind {
        SymbolKind::Function { func_id, .. } => Some(func_id),
        _ => None,
    }
}
