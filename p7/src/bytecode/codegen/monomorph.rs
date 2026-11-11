use crate::errors::SemanticError;
use crate::errors::SourcePos;
use crate::intern::InternedString;
use crate::{
    ast::{Identifier, Type as ParsedType},
    semantic::{
        Enum, Function, FunctionId, PrimitiveType, Struct, Symbol, SymbolKind, Type,
        TypeDefinition, TypeId,
    },
};

use super::{Generator, SYNTHETIC_COL, SYNTHETIC_LINE, SaResult};

impl Generator {
    /// Monomorphize a generic struct with concrete type arguments
    pub(super) fn monomorphize_struct(
        &mut self,
        base_type_id: TypeId,
        type_args: Vec<Type>,
        _base_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<Type> {
        // Check cache first
        let cache_key = (base_type_id, type_args.clone());
        if let Some(&cached_type_id) = self.symbol_table.monomorphization_cache.get(&cache_key) {
            return Ok(Type::Struct(cached_type_id));
        }

        // Get the base generic struct definition
        let base_struct = match self.symbol_table.get_type(base_type_id) {
            TypeDefinition::Struct(s) => s.clone(),
            _ => {
                return Err(SemanticError::TypeMismatch {
                    lhs: "struct".to_string(),
                    rhs: "non-struct".to_string(),
                    pos: SourcePos::at(line, col),
                });
            }
        };

        // Validate number of type arguments matches type parameters
        Self::validate_type_arg_count(
            base_struct.type_parameters.len(),
            type_args.len(),
            line,
            col,
        )?;

        // If the struct has no type parameters, just return it as-is
        if base_struct.type_parameters.is_empty() {
            return Ok(Type::Struct(base_type_id));
        }

        // An imported generic must be instantiated by the module that declares
        // it: its method bodies and field-default expressions name that
        // module's symbols (`specs/language-gaps.md` #25/#28/#29).
        if let Some(source) = base_struct.source_module.clone()
            && source != self._current_module_path
            && let Some(ty) = self.instantiate_foreign_generic_type(
                &source,
                &base_struct.qualified_name,
                &type_args,
                line,
                col,
            )?
        {
            self.symbol_table.monomorphization_cache.insert(
                cache_key,
                match ty {
                    Type::Struct(id) | Type::Enum(id) => id,
                    _ => unreachable!("foreign instantiation is a struct or enum"),
                },
            );
            return Ok(ty);
        }

        // Validate type parameter bounds
        self.check_type_param_bounds(
            &base_struct.type_parameters,
            &base_struct.type_param_bounds,
            &type_args,
            &base_struct.qualified_name,
            line,
            col,
        )?;

        // Get the parsed field types
        let parsed_field_types = base_struct.generic_field_types.as_ref().ok_or_else(|| {
            SemanticError::TypeMismatch {
                lhs: "generic struct".to_string(),
                rhs: "missing generic field types".to_string(),
                pos: SourcePos::at(line, col),
            }
        })?;

        // Build type parameter substitution map for parsed types
        let mut parsed_type_substitution: std::collections::HashMap<InternedString, ParsedType> =
            std::collections::HashMap::new();
        for (param_name, concrete_type) in base_struct.type_parameters.iter().zip(type_args.iter())
        {
            // Convert the semantic Type back to ParsedType for substitution
            let parsed_type = self.type_to_parsed_type(concrete_type);
            parsed_type_substitution.insert(param_name.clone(), parsed_type);
        }

        // Substitute and resolve field types
        let mut monomorphized_fields: Vec<(InternedString, Type)> = Vec::new();
        for (i, (field_name, _)) in base_struct.fields.iter().enumerate() {
            let parsed_field_type = &parsed_field_types[i];
            let substituted_parsed_type =
                self.substitute_parsed_type(parsed_field_type, &parsed_type_substitution);
            let resolved_type = self.get_semantic_type(&substituted_parsed_type)?;
            if self.type_contains_ref(&resolved_type) {
                return Err(SemanticError::Other(format!(
                    "Struct field '{}' cannot contain non-escapable ref<T> type '{}' at line {} column {}",
                    field_name,
                    self.type_to_string(&resolved_type),
                    line,
                    col
                )));
            }
            monomorphized_fields.push((field_name.clone(), resolved_type));
        }

        // Create monomorphized struct name
        let type_args_str = type_args
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let monomorphized_name =
            InternedString::from(format!("{}<{}>", base_struct.qualified_name, type_args_str));
        let monomorphized_name_for_symbol = monomorphized_name.clone();

        // Create the monomorphized struct
        let monomorphized_struct = Struct {
            qualified_name: monomorphized_name,
            is_pub: base_struct.is_pub,
            fields: monomorphized_fields,
            field_visibility: base_struct.field_visibility.clone(),
            field_defaults: base_struct.field_defaults.clone(),
            field_default_thunks: Vec::new(),
            attributes: base_struct.attributes.clone(),
            type_parameters: Vec::new(), // Monomorphized structs have no type parameters
            type_param_bounds: Vec::new(),
            generic_field_types: None,
            monomorphization: Some((base_type_id, type_args.clone())),
            conforming_to: base_struct.conforming_to.clone(),
            conforming_to_args: base_struct.conforming_to_args.clone(),
            methods: base_struct.methods.clone(), // Copy methods from base
            source_module: base_struct.source_module.clone(),
        };

        // Add to type table
        let new_type_id = self
            .symbol_table
            .add_type(TypeDefinition::Struct(monomorphized_struct));
        self.register_monomorphized_type_symbol(&monomorphized_name_for_symbol, new_type_id);

        // Cache it
        self.symbol_table
            .monomorphization_cache
            .insert(cache_key, new_type_id);

        self.materialize_conformance(new_type_id, base_type_id, &type_args, line, col)?;

        // Reserve a default thunk per defaulted field, now that the field
        // types are concrete.
        let field_types: Vec<Type> = match self.symbol_table.get_type(new_type_id) {
            TypeDefinition::Struct(s) => s.fields.iter().map(|(_, ty)| ty.clone()).collect(),
            _ => Vec::new(),
        };
        for (idx, default_expr) in base_struct.field_defaults.iter().enumerate() {
            let Some(default_expr) = default_expr else {
                continue;
            };
            let Some(expected_type) = field_types.get(idx).cloned() else {
                continue;
            };
            let field_name = base_struct
                .fields
                .get(idx)
                .map(|(name, _)| name.to_string())
                .unwrap_or_else(|| idx.to_string());
            self.reserve_default_thunk(
                super::defaults::DefaultOwner::StructField(new_type_id),
                idx,
                default_expr.clone(),
                expected_type,
                format!("field '{}'", field_name),
                SourcePos::at(line, col),
            )?;
        }

        Ok(Type::Struct(new_type_id))
    }

    pub(super) fn monomorphize_enum(
        &mut self,
        base_type_id: TypeId,
        type_args: Vec<Type>,
        _base_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<Type> {
        // Check cache first
        let cache_key = (base_type_id, type_args.clone());
        if let Some(&cached_type_id) = self.symbol_table.monomorphization_cache.get(&cache_key) {
            return Ok(Type::Enum(cached_type_id));
        }

        // Get the base generic enum definition
        let base_enum = match self.symbol_table.get_type(base_type_id) {
            TypeDefinition::Enum(e) => e.clone(),
            _ => {
                return Err(SemanticError::TypeMismatch {
                    lhs: "enum".to_string(),
                    rhs: "non-enum".to_string(),
                    pos: SourcePos::at(line, col),
                });
            }
        };

        // Validate number of type arguments matches type parameters
        Self::validate_type_arg_count(base_enum.type_parameters.len(), type_args.len(), line, col)?;

        // If the enum has no type parameters, just return it as-is
        if base_enum.type_parameters.is_empty() {
            return Ok(Type::Enum(base_type_id));
        }

        // See `monomorphize_struct`: an imported generic is instantiated by its
        // defining module.
        if let Some(source) = base_enum.source_module.clone()
            && source != self._current_module_path
            && let Some(ty) = self.instantiate_foreign_generic_type(
                &source,
                &base_enum.qualified_name,
                &type_args,
                line,
                col,
            )?
        {
            self.symbol_table.monomorphization_cache.insert(
                cache_key,
                match ty {
                    Type::Struct(id) | Type::Enum(id) => id,
                    _ => unreachable!("foreign instantiation is a struct or enum"),
                },
            );
            return Ok(ty);
        }

        // Validate type parameter bounds
        self.check_type_param_bounds(
            &base_enum.type_parameters,
            &base_enum.type_param_bounds,
            &type_args,
            &base_enum.qualified_name,
            line,
            col,
        )?;

        // Get the parsed variant field types
        let parsed_variant_types = base_enum.generic_variant_types.as_ref().ok_or_else(|| {
            SemanticError::TypeMismatch {
                lhs: "generic enum".to_string(),
                rhs: "missing generic variant types".to_string(),
                pos: SourcePos::at(line, col),
            }
        })?;

        // Build type parameter substitution map for parsed types
        let mut parsed_type_substitution: std::collections::HashMap<InternedString, ParsedType> =
            std::collections::HashMap::new();
        for (param_name, concrete_type) in base_enum.type_parameters.iter().zip(type_args.iter()) {
            // Convert the semantic Type back to ParsedType for substitution
            let parsed_type = self.type_to_parsed_type(concrete_type);
            parsed_type_substitution.insert(param_name.clone(), parsed_type);
        }

        // Substitute and resolve variant field types
        let mut monomorphized_variants: Vec<(InternedString, Vec<Type>)> = Vec::new();
        for (i, (variant_name, _)) in base_enum.variants.iter().enumerate() {
            let parsed_field_types = &parsed_variant_types[i];
            let mut resolved_field_types = Vec::new();

            for parsed_field_type in parsed_field_types {
                let substituted_parsed_type =
                    self.substitute_parsed_type(parsed_field_type, &parsed_type_substitution);
                let resolved_type = self.get_semantic_type(&substituted_parsed_type)?;
                if self.type_contains_ref(&resolved_type) {
                    return Err(SemanticError::Other(format!(
                        "Enum variant '{}' cannot contain non-escapable ref<T> payload type '{}' at line {} column {}",
                        variant_name,
                        self.type_to_string(&resolved_type),
                        line,
                        col
                    )));
                }
                resolved_field_types.push(resolved_type);
            }

            monomorphized_variants.push((variant_name.clone(), resolved_field_types));
        }

        // Create monomorphized enum name
        let type_args_str = type_args
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let monomorphized_name =
            InternedString::from(format!("{}<{}>", base_enum.qualified_name, type_args_str));
        let monomorphized_name_for_symbol = monomorphized_name.clone();

        // Create the monomorphized enum
        let monomorphized_enum = Enum {
            qualified_name: monomorphized_name,
            is_pub: base_enum.is_pub,
            variants: monomorphized_variants,
            attributes: base_enum.attributes.clone(),
            type_parameters: Vec::new(), // Monomorphized enums have no type parameters
            type_param_bounds: Vec::new(),
            generic_variant_types: None,
            monomorphization: Some((base_type_id, type_args.clone())),
            conforming_to: base_enum.conforming_to.clone(),
            conforming_to_args: base_enum.conforming_to_args.clone(),
            methods: base_enum.methods.clone(), // Copy methods from base
            source_module: base_enum.source_module.clone(),
        };

        // Add to type table
        let new_type_id = self
            .symbol_table
            .add_type(TypeDefinition::Enum(monomorphized_enum));
        self.register_monomorphized_type_symbol(&monomorphized_name_for_symbol, new_type_id);

        // Cache it
        self.symbol_table
            .monomorphization_cache
            .insert(cache_key, new_type_id);

        self.materialize_conformance(new_type_id, base_type_id, &type_args, line, col)?;

        Ok(Type::Enum(new_type_id))
    }

    /// Request an instantiation of an imported generic type from its defining
    /// module and import the result.
    ///
    /// Returns `None` when the module cannot be reached, so the caller falls
    /// back to instantiating locally (which still works for a plain data type
    /// with no methods and no defaults).
    fn instantiate_foreign_generic_type(
        &mut self,
        source_module: &InternedString,
        base_qualified_name: &InternedString,
        type_args: &[Type],
        line: usize,
        col: usize,
    ) -> SaResult<Option<Type>> {
        let type_name = match base_qualified_name.rsplit_once('.') {
            Some((_, last)) => InternedString::from(last),
            None => base_qualified_name.clone(),
        };

        let instantiated_name = self.request_external_type_instantiation(
            source_module,
            &type_name,
            type_args,
            line,
            col,
        )?;

        let module = self
            .imported_modules
            .get(source_module)
            .cloned()
            .ok_or_else(|| SemanticError::TypeNotFound {
                name: instantiated_name.to_string(),
                pos: SourcePos::at(line, col),
            })?;

        let Some((imported_type_id, qualified_name)) = module
            .symbols
            .first()
            .and_then(|root| root.children.get(instantiated_name.as_str()).copied())
            .and_then(|id| module.symbols.get(id as usize))
            .and_then(|sym| match sym.kind {
                SymbolKind::Type(type_id) => Some((type_id, sym.qualified_name.clone())),
                _ => None,
            })
        else {
            return Ok(None);
        };

        if let Some(existing) = self
            .symbol_table
            .find_symbol_by_qualified_name(&qualified_name)
            && let SymbolKind::Type(existing_id) = existing.kind
        {
            return Ok(Some(self.type_from_type_id(existing_id)));
        }

        let mut type_map = std::collections::HashMap::new();
        let new_type_id = self.import_type_from_module(&module, imported_type_id, &mut type_map)?;
        self.symbol_table.insert_symbol_at_root(Symbol::new(
            instantiated_name.clone(),
            qualified_name,
            SymbolKind::Type(new_type_id),
        ));

        Ok(Some(self.type_from_type_id(new_type_id)))
    }

    fn type_from_type_id(&self, type_id: TypeId) -> Type {
        match self.symbol_table.get_type(type_id) {
            TypeDefinition::Enum(_) => Type::Enum(type_id),
            _ => Type::Struct(type_id),
        }
    }

    /// Give a monomorphized type a root-scope symbol under its mangled
    /// qualified name (`$root.Wrapper<int>`).
    ///
    /// Round-tripping a monomorphized type through `type_to_parsed_type` (which
    /// every `Self` substitution does) renders it by qualified name, and
    /// `resolve_qualified_type_name` resolves such synthetic names by looking
    /// the symbol up. The name is mangled, so it cannot collide with anything
    /// the user can spell.
    fn register_monomorphized_type_symbol(&mut self, name: &InternedString, type_id: TypeId) {
        if self
            .symbol_table
            .find_symbol_by_qualified_name(name)
            .is_some()
        {
            return;
        }
        // The symbol's *name* is the last path segment (`Wrapper<int>`), which
        // is the key both `resolve_external_method` and the runtime's
        // `resolve_external_symbol_id` split a `Type.method` external call on.
        // Its qualified name stays fully qualified so `Self` substitution
        // round-trips through `resolve_qualified_type_name`.
        let short_name = match name.rsplit_once('.') {
            Some((_, last)) => InternedString::from(last),
            None => name.clone(),
        };
        self.symbol_table.insert_symbol_at_root(Symbol::new(
            short_name,
            name.clone(),
            SymbolKind::Type(type_id),
        ));
    }

    /// Monomorphize every method a monomorphized type needs in order to satisfy
    /// the protos it declares conformance to, hang them off the type's symbol
    /// (the runtime vtable is built from those children), and only then check
    /// conformance.
    ///
    /// A generic type's method signatures are placeholders (`unit`) until it is
    /// instantiated, so conformance cannot be checked at the declaration —
    /// `check_struct_conformance` is skipped there and run here instead, where
    /// the signatures are concrete and the diagnostic can name the offending
    /// instantiation.
    fn materialize_conformance(
        &mut self,
        mono_type_id: TypeId,
        base_type_id: TypeId,
        type_args: &[Type],
        line: usize,
        col: usize,
    ) -> SaResult<()> {
        let (conforming_to, conforming_to_args, mono_qualified_name, is_enum) =
            match self.symbol_table.get_type(mono_type_id) {
                TypeDefinition::Struct(s) => (
                    s.conforming_to.clone(),
                    s.conforming_to_args.clone(),
                    s.qualified_name.clone(),
                    false,
                ),
                TypeDefinition::Enum(e) => (
                    e.conforming_to.clone(),
                    e.conforming_to_args.clone(),
                    e.qualified_name.clone(),
                    true,
                ),
                TypeDefinition::Proto(_) => return Ok(()),
            };
        if conforming_to.is_empty() {
            return Ok(());
        }

        let mut method_names: Vec<InternedString> = Vec::new();
        for &proto_id in &conforming_to {
            let TypeDefinition::Proto(proto) = self.symbol_table.get_type(proto_id) else {
                continue;
            };
            let names: Vec<InternedString> = if !proto.methods.is_empty() {
                proto.methods.iter().map(|(n, _, _)| n.clone()).collect()
            } else {
                proto
                    .method_templates
                    .iter()
                    .map(|(n, _, _)| n.clone())
                    .collect()
            };
            for name in names {
                if !method_names.contains(&name) {
                    method_names.push(name);
                }
            }
        }

        let (Some(base_symbol_id), Some(mono_symbol_id)) = (
            self.symbol_table.find_symbol_for_type(base_type_id),
            self.symbol_table.find_symbol_for_type(mono_type_id),
        ) else {
            return Ok(());
        };
        let self_type = if is_enum {
            Type::Enum(mono_type_id)
        } else {
            Type::Struct(mono_type_id)
        };

        self.materialize_methods(
            &method_names,
            base_symbol_id,
            mono_symbol_id,
            &mono_qualified_name,
            &self_type,
            type_args,
            line,
            col,
        )?;

        self.check_struct_conformance(mono_type_id, &conforming_to, &conforming_to_args, line, col)
    }

    /// Monomorphize `method_names` of a generic type at `type_args` and hang
    /// each result off the instantiated type's symbol under its plain name.
    ///
    /// Two lookups depend on those children: the runtime vtable
    /// (`build_vtable`) and `find_type_method` / `resolve_external_method`,
    /// which address a method as `<type qualified name>.<method>`. The alias
    /// carries a placeholder address that `patch_generic_aliases` copies from
    /// the monomorphized symbol once its body has been generated.
    #[allow(clippy::too_many_arguments)]
    fn materialize_methods(
        &mut self,
        method_names: &[InternedString],
        base_symbol_id: u32,
        mono_symbol_id: u32,
        mono_qualified_name: &InternedString,
        self_type: &Type,
        type_args: &[Type],
        line: usize,
        col: usize,
    ) -> SaResult<()> {
        for method_name in method_names {
            let Some(base_func_id) = self
                .symbol_table
                .get_symbol(base_symbol_id)
                .and_then(|s| s.children.get(method_name).copied())
                .and_then(|id| self.symbol_table.get_symbol(id))
                .and_then(|s| s.get_func_id())
            else {
                // Missing entirely — `check_struct_conformance` reports it.
                continue;
            };

            if self
                .symbol_table
                .get_symbol(mono_symbol_id)
                .is_some_and(|s| s.children.contains_key(method_name))
            {
                continue;
            }

            let (_addr, mono_func_id, origin_symbol_id) = self.monomorphize_function_with_self(
                base_func_id,
                type_args.to_vec(),
                Some(self_type.clone()),
                method_name,
                line,
                col,
            )?;

            let alias = Symbol::new(
                method_name.clone(),
                InternedString::from(format!("{}.{}", mono_qualified_name, method_name)),
                SymbolKind::Function {
                    func_id: mono_func_id,
                    address: 0xFFFFFFFF,
                },
            );
            let alias_id = self.symbol_table.insert_symbol_under(mono_symbol_id, alias);
            self.generic_alias_symbols
                .push((origin_symbol_id, alias_id));
        }
        Ok(())
    }

    /// Materialize *every* method of a monomorphized type, for an instantiation
    /// requested by another module: the importer reaches methods by name
    /// through `CallExternal`, so it is not enough to monomorphize the ones a
    /// local call site happened to need.
    ///
    /// Methods carrying their *own* type parameters are skipped — those cannot
    /// be instantiated without arguments from a call site.
    pub(super) fn materialize_all_methods(
        &mut self,
        mono_type_id: TypeId,
        base_type_id: TypeId,
        type_args: &[Type],
    ) -> SaResult<()> {
        let (Some(base_symbol_id), Some(mono_symbol_id)) = (
            self.symbol_table.find_symbol_for_type(base_type_id),
            self.symbol_table.find_symbol_for_type(mono_type_id),
        ) else {
            return Ok(());
        };

        let mono_qualified_name = match self.symbol_table.get_type(mono_type_id) {
            TypeDefinition::Struct(s) => s.qualified_name.clone(),
            TypeDefinition::Enum(e) => e.qualified_name.clone(),
            TypeDefinition::Proto(_) => return Ok(()),
        };
        let self_type = match self.symbol_table.get_type(mono_type_id) {
            TypeDefinition::Enum(_) => Type::Enum(mono_type_id),
            _ => Type::Struct(mono_type_id),
        };

        let method_names: Vec<InternedString> = self
            .symbol_table
            .get_symbol(base_symbol_id)
            .map(|s| {
                s.children
                    .iter()
                    .filter_map(|(name, id)| {
                        let sym = self.symbol_table.get_symbol(*id)?;
                        let func_id = sym.get_func_id()?;
                        // Own type parameters are those beyond the type's.
                        let func = self.symbol_table.get_function(func_id);
                        (func.type_parameters.len() <= type_args.len()).then(|| name.clone())
                    })
                    .collect()
            })
            .unwrap_or_default();

        self.materialize_methods(
            &method_names,
            base_symbol_id,
            mono_symbol_id,
            &mono_qualified_name,
            &self_type,
            type_args,
            SYNTHETIC_LINE,
            SYNTHETIC_COL,
        )
    }

    /// Monomorphize a generic function with concrete type arguments
    pub(super) fn monomorphize_function(
        &mut self,
        base_func_id: FunctionId,
        type_args: Vec<Type>,
        base_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<(u32, FunctionId, u32)> {
        self.monomorphize_function_with_self(base_func_id, type_args, None, base_name, line, col)
    }

    /// As `monomorphize_function`, but binding `Self` to `self_type` while the
    /// signature is substituted and while the body is generated.
    ///
    /// A method declared inside a generic type is generic in the *type's*
    /// parameters (`type_parameters` is stored as `enclosing ++ own`), and its
    /// receiver is spelled `Self` — `ref self` parses as `ref<Self>`. Resolving
    /// `Self` from the symbol chain would find the *base* generic declaration,
    /// so the concrete instantiation has to be passed in explicitly.
    pub(super) fn monomorphize_function_with_self(
        &mut self,
        base_func_id: FunctionId,
        type_args: Vec<Type>,
        self_type: Option<Type>,
        _base_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<(u32, FunctionId, u32)> {
        // Returns (address, func_id, symbol_id)
        // Check cache first
        let cache_key = (base_func_id, type_args.clone());
        if let Some(&cached_func_id) = self
            .symbol_table
            .function_monomorphization_cache
            .get(&cache_key)
        {
            // Find the address of the cached function
            let cached_func = self.symbol_table.get_function(cached_func_id);

            // Find the symbol with this function's qualified name
            for (idx, symbol) in self.symbol_table.symbols.iter().enumerate() {
                if symbol.qualified_name == cached_func.qualified_name
                    && let SymbolKind::Function { address, func_id } = symbol.kind
                {
                    return Ok((address, func_id, idx as u32));
                }
            }

            return Err(SemanticError::TypeMismatch {
                lhs: "function symbol".to_string(),
                rhs: "not found".to_string(),
                pos: SourcePos::at(line, col),
            });
        }

        // Get the base generic function definition
        let base_func = self.symbol_table.get_function(base_func_id).clone();

        // Validate number of type arguments matches type parameters
        Self::validate_type_arg_count(base_func.type_parameters.len(), type_args.len(), line, col)?;

        // If the function has no type parameters, just return it as-is
        if base_func.type_parameters.is_empty() {
            // Find the address and symbol_id of the base function
            for (idx, symbol) in self.symbol_table.symbols.iter().enumerate() {
                if symbol.qualified_name == base_func.qualified_name
                    && let SymbolKind::Function { address, func_id } = symbol.kind
                {
                    return Ok((address, func_id, idx as u32));
                }
            }
            return Err(SemanticError::TypeMismatch {
                lhs: "function symbol".to_string(),
                rhs: "not found".to_string(),
                pos: SourcePos::at(line, col),
            });
        }

        // Validate type parameter bounds
        self.check_type_param_bounds(
            &base_func.type_parameters,
            &base_func.type_param_bounds,
            &type_args,
            &base_func.qualified_name,
            line,
            col,
        )?;

        // Get the parsed parameter types and return type
        let parsed_param_types =
            base_func
                .generic_param_types
                .as_ref()
                .ok_or_else(|| SemanticError::TypeMismatch {
                    lhs: "generic function".to_string(),
                    rhs: "missing generic parameter types".to_string(),
                    pos: SourcePos::at(line, col),
                })?;

        let parsed_return_type = base_func.generic_return_type.as_ref();

        // Intrinsic generic functions (e.g. `@intrinsic(name="builtin.min")
        // pub fn min<T: Ord>(a: T, b: T) -> T;`) are signature-only: there is
        // no body to monomorphize. We still need a monomorphized *signature*
        // so the call site type-checks against the substituted parameter and
        // return types; codegen then lowers the call to the host intrinsic
        // rather than to a generated body.
        //
        // NOTE: the parser records an *empty* body (`vec![]`) rather than
        // `None` for an intrinsic declaration, so the intrinsic check has to
        // come first — otherwise we would queue an empty block for generation
        // and it would type-check as `unit` against the declared return type.
        let body = if base_func.intrinsic_name.is_some() {
            None
        } else {
            match base_func.generic_body.as_ref() {
                Some(body) => Some(body),
                None => {
                    return Err(SemanticError::TypeMismatch {
                        lhs: "generic function".to_string(),
                        rhs: "missing generic body".to_string(),
                        pos: SourcePos::at(line, col),
                    });
                }
            }
        };

        // Build type parameter substitution map for parsed types
        let mut parsed_type_substitution: std::collections::HashMap<InternedString, ParsedType> =
            std::collections::HashMap::new();
        for (param_name, concrete_type) in base_func.type_parameters.iter().zip(type_args.iter()) {
            // Convert the semantic Type back to ParsedType for substitution
            let parsed_type = self.type_to_parsed_type(concrete_type);
            parsed_type_substitution.insert(param_name.clone(), parsed_type);
        }
        if let Some(self_ty) = &self_type {
            let parsed_self = self.type_to_parsed_type(self_ty);
            parsed_type_substitution.insert(InternedString::from("Self"), parsed_self);
        }

        // Substitute and resolve parameter types
        let mut monomorphized_params: Vec<Type> = Vec::new();
        for parsed_param_type in parsed_param_types.iter() {
            let substituted_parsed_type =
                self.substitute_parsed_type(parsed_param_type, &parsed_type_substitution);
            let resolved_type = self.get_semantic_type(&substituted_parsed_type)?;
            monomorphized_params.push(resolved_type);
        }

        // Substitute and resolve return type
        let monomorphized_return_type = if let Some(parsed_ret) = parsed_return_type {
            let substituted_parsed_type =
                self.substitute_parsed_type(parsed_ret, &parsed_type_substitution);
            self.get_semantic_type(&substituted_parsed_type)?
        } else {
            Type::Primitive(PrimitiveType::Unit)
        };

        // Create monomorphized function name
        let type_args_str = type_args
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let monomorphized_name =
            InternedString::from(format!("{}<{}>", base_func.qualified_name, type_args_str));

        // Create the monomorphized function metadata
        let monomorphized_func = Function {
            qualified_name: monomorphized_name.clone(),
            is_pub: base_func.is_pub,
            is_associated_value: base_func.is_associated_value,
            params: monomorphized_params.clone(),
            param_names: base_func.param_names.clone(),
            param_defaults: base_func.param_defaults.clone(),
            param_default_thunks: Vec::new(),
            return_type: monomorphized_return_type,
            attributes: base_func.attributes.clone(),
            intrinsic_name: base_func.intrinsic_name.clone(),
            type_parameters: Vec::new(), // Monomorphized functions have no type parameters
            type_param_bounds: Vec::new(),
            generic_param_types: None,
            generic_return_type: None,
            generic_body: None,
            monomorphization: Some((base_func_id, type_args.clone())),
        };

        // Add to function table
        let new_func_id = self.symbol_table.add_function(monomorphized_func.clone());

        // Reserve a default thunk per defaulted parameter, now that the
        // parameter types are concrete. The base generic's parameter types are
        // placeholders, so this is the first point at which a default can be
        // type-checked and compiled.
        for (idx, default_expr) in base_func.param_defaults.iter().enumerate() {
            let Some(default_expr) = default_expr else {
                continue;
            };
            let Some(expected_type) = monomorphized_params.get(idx).cloned() else {
                continue;
            };
            let param_name = base_func
                .param_names
                .get(idx)
                .map(|name| name.to_string())
                .unwrap_or_else(|| idx.to_string());
            self.reserve_default_thunk(
                super::defaults::DefaultOwner::FunctionParam(new_func_id),
                idx,
                default_expr.clone(),
                expected_type,
                format!("parameter '{}'", param_name),
                SourcePos::at(line, col),
            )?;
        }

        // Cache it
        self.symbol_table
            .function_monomorphization_cache
            .insert(cache_key, new_func_id);

        // Create symbol for the monomorphized function with placeholder address
        // We'll generate the actual bytecode later to avoid inline generation.
        //
        // The symbol's *name* is the mangled `foo<int>` form, NOT the base name.
        // `push_symbol` registers the symbol in the enclosing scope's `children`
        // map keyed by name, and that entry outlives the matching `pop_symbol`
        // (which only unwinds `symbol_chain`). Registering under the base name
        // therefore permanently overwrote the generic declaration, so a second
        // instantiation at a different type in the same scope resolved `foo` to
        // the already-monomorphized `foo<int>` and failed with
        // "0 type parameters / 1 type arguments". Callers reach this symbol via
        // the returned `symbol_id` or by scanning `symbols` for the qualified
        // name, so nothing depends on the base-name entry.
        let symbol = Symbol::new(
            monomorphized_name.clone(),
            monomorphized_name.clone(),
            SymbolKind::Function {
                func_id: new_func_id,
                address: 0xFFFFFFFF, // Placeholder - will be updated when bytecode is generated
            },
        );

        self.symbol_table.push_symbol(symbol);
        let symbol_id = (self.symbol_table.symbols.len() - 1) as u32;

        // Queue this monomorphization for later bytecode generation. Intrinsic
        // generics have no body to generate — the call site emits `InvokeHost`
        // straight from `intrinsic_name`, so there is nothing to queue.
        if let Some(body) = body {
            let type_bindings: std::collections::HashMap<InternedString, Type> = base_func
                .type_parameters
                .iter()
                .cloned()
                .zip(type_args.iter().cloned())
                .collect();
            self.pending_monomorphizations.push((
                symbol_id,
                new_func_id,
                body.clone(),
                monomorphized_func.param_names.clone(),
                monomorphized_params.clone(),
                self_type.clone(),
                type_bindings,
            ));
        }

        // Don't generate bytecode here - it will be generated later
        // Just return the symbol_id so the caller can emit a call instruction
        self.symbol_table.pop_symbol();

        Ok((0xFFFFFFFF, new_func_id, symbol_id))
    }

    /// Convert a semantic Type to a ParsedType (for substitution purposes).
    ///
    /// Generic substitution happens in the *parsed* domain (see
    /// `substitute_parsed_type`), so every concrete type argument has to make
    /// the round trip back through `get_semantic_type`. This conversion must
    /// therefore be **total**: a variant rendered as a plain identifier that no
    /// scope defines resurfaces as `TypeNotFound` at line 0 column 0, far from
    /// the real call site (`specs/language-gaps.md` #27 — `array<fn(..)>`,
    /// `array<(T, U)>`, `array<box<Proto<T>>>` and generic instantiations at
    /// those type arguments all failed that way). The match is deliberately
    /// exhaustive so a new `Type` variant is a compile error rather than a
    /// mystery diagnostic.
    pub(super) fn type_to_parsed_type(&self, ty: &Type) -> ParsedType {
        match ty {
            Type::Primitive(p) => {
                let name = match p {
                    PrimitiveType::Int => "int",
                    PrimitiveType::I8 => "i8",
                    PrimitiveType::U8 => "u8",
                    PrimitiveType::I16 => "i16",
                    PrimitiveType::U16 => "u16",
                    PrimitiveType::I32 => "i32",
                    PrimitiveType::U32 => "u32",
                    PrimitiveType::I64 => "i64",
                    PrimitiveType::U64 => "u64",
                    PrimitiveType::Float => "float",
                    PrimitiveType::Bool => "bool",
                    PrimitiveType::Char => "char",
                    PrimitiveType::String => "string",
                    PrimitiveType::Unit => "unit",
                };
                ParsedType::Identifier(Identifier {
                    name: InternedString::from(name),
                    line: SYNTHETIC_LINE,
                    col: SYNTHETIC_COL,
                })
            }
            Type::Reference(inner) => {
                ParsedType::Reference(Box::new(self.type_to_parsed_type(inner)))
            }
            Type::RefMut(inner) => ParsedType::RefMut(Box::new(self.type_to_parsed_type(inner))),
            Type::RetainedReference(inner) => {
                ParsedType::RetainedReference(Box::new(self.type_to_parsed_type(inner)))
            }
            Type::Array(inner) => ParsedType::Array(Box::new(self.type_to_parsed_type(inner))),
            Type::BoxType(inner) => ParsedType::Generic {
                base: Identifier {
                    name: InternedString::from("box"),
                    line: SYNTHETIC_LINE,
                    col: SYNTHETIC_COL,
                },
                type_args: vec![self.type_to_parsed_type(inner)],
            },
            Type::HandleType(inner) => ParsedType::Generic {
                base: Identifier {
                    name: InternedString::from("handle"),
                    line: SYNTHETIC_LINE,
                    col: SYNTHETIC_COL,
                },
                type_args: vec![self.type_to_parsed_type(inner)],
            },
            Type::Struct(type_id) => {
                // Get the struct name from the symbol table
                let type_def = self.symbol_table.get_type(*type_id);
                if let TypeDefinition::Struct(s) = type_def {
                    ParsedType::Identifier(Identifier {
                        name: s.qualified_name.clone(),
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    })
                } else {
                    // Fallback
                    ParsedType::Identifier(Identifier {
                        name: InternedString::from(format!("struct_{}", type_id)),
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    })
                }
            }
            Type::Enum(type_id) => {
                // Get the enum name from the symbol table
                let type_def = self.symbol_table.get_type(*type_id);
                if let TypeDefinition::Enum(e) = type_def {
                    ParsedType::Identifier(Identifier {
                        name: e.qualified_name.clone(),
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    })
                } else {
                    // Fallback
                    ParsedType::Identifier(Identifier {
                        name: InternedString::from(format!("enum_{}", type_id)),
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    })
                }
            }
            Type::Proto(type_id) => {
                // Recover the proto's qualified name so the resulting ParsedType
                // round-trips through `get_semantic_type` (which uses
                // `resolve_qualified_type_name` for dotted names). Without this
                // arm, nullable / array element types whose inner is a `Proto`
                // would fall into the `_` arm below and stringify as
                // `proto(N)` — an identifier that no scope ever defines.
                let type_def = self.symbol_table.get_type(*type_id);
                if let TypeDefinition::Proto(p) = type_def {
                    ParsedType::Identifier(Identifier {
                        name: p.qualified_name.clone(),
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    })
                } else {
                    ParsedType::Identifier(Identifier {
                        name: InternedString::from(format!("proto_{}", type_id)),
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    })
                }
            }
            Type::Nullable(inner) => {
                ParsedType::Nullable(Box::new(self.type_to_parsed_type(inner)))
            }
            Type::ProtoGeneric { base, args } => {
                // Same round-trip requirement as `Type::Proto`, with the type
                // arguments carried along so `get_semantic_type` rebuilds a
                // `ProtoGeneric` rather than the bare base proto.
                let name = match self.symbol_table.get_type(*base) {
                    TypeDefinition::Proto(p) => p.qualified_name.clone(),
                    _ => InternedString::from(format!("proto_{}", base)),
                };
                ParsedType::Generic {
                    base: Identifier {
                        name,
                        line: SYNTHETIC_LINE,
                        col: SYNTHETIC_COL,
                    },
                    type_args: args.iter().map(|a| self.type_to_parsed_type(a)).collect(),
                }
            }
            Type::Function {
                params,
                return_type,
            } => ParsedType::Function {
                param_types: params.iter().map(|p| self.type_to_parsed_type(p)).collect(),
                return_type: Box::new(self.type_to_parsed_type(return_type)),
            },
            Type::Tuple(elements) => ParsedType::Tuple(
                elements
                    .iter()
                    .map(|t| self.type_to_parsed_type(t))
                    .collect(),
            ),
            Type::Map(key, value) => ParsedType::Generic {
                base: Identifier {
                    name: InternedString::from("HashMap"),
                    line: SYNTHETIC_LINE,
                    col: SYNTHETIC_COL,
                },
                type_args: vec![
                    self.type_to_parsed_type(key),
                    self.type_to_parsed_type(value),
                ],
            },
        }
    }

    /// Substitute type parameters in a ParsedType
    pub(super) fn substitute_parsed_type(
        &self,
        parsed_type: &ParsedType,
        substitution: &std::collections::HashMap<InternedString, ParsedType>,
    ) -> ParsedType {
        match parsed_type {
            ParsedType::Identifier(ident) => {
                // Check if this identifier is a type parameter
                if let Some(concrete_type) = substitution.get(&ident.name) {
                    concrete_type.clone()
                } else {
                    parsed_type.clone()
                }
            }
            ParsedType::Reference(inner) => {
                ParsedType::Reference(Box::new(self.substitute_parsed_type(inner, substitution)))
            }
            ParsedType::RefMut(inner) => {
                ParsedType::RefMut(Box::new(self.substitute_parsed_type(inner, substitution)))
            }
            ParsedType::RetainedReference(inner) => ParsedType::RetainedReference(Box::new(
                self.substitute_parsed_type(inner, substitution),
            )),
            ParsedType::Array(inner) => {
                ParsedType::Array(Box::new(self.substitute_parsed_type(inner, substitution)))
            }
            ParsedType::Nullable(inner) => {
                ParsedType::Nullable(Box::new(self.substitute_parsed_type(inner, substitution)))
            }
            ParsedType::Generic { base, type_args } => {
                let substituted_args: Vec<ParsedType> = type_args
                    .iter()
                    .map(|arg| self.substitute_parsed_type(arg, substitution))
                    .collect();
                ParsedType::Generic {
                    base: base.clone(),
                    type_args: substituted_args,
                }
            }
            ParsedType::Function {
                param_types,
                return_type,
            } => {
                let substituted_params: Vec<ParsedType> = param_types
                    .iter()
                    .map(|p| self.substitute_parsed_type(p, substitution))
                    .collect();
                let substituted_ret = self.substitute_parsed_type(return_type, substitution);
                ParsedType::Function {
                    param_types: substituted_params,
                    return_type: Box::new(substituted_ret),
                }
            }
            ParsedType::Tuple(elements) => {
                let substituted_elements: Vec<ParsedType> = elements
                    .iter()
                    .map(|t| self.substitute_parsed_type(t, substitution))
                    .collect();
                ParsedType::Tuple(substituted_elements)
            }
        }
    }

    /// Check that concrete type arguments satisfy all proto bounds declared on type parameters.
    /// `type_param_names` and `type_param_bounds` are parallel arrays; `type_args` maps 1:1.
    fn check_type_param_bounds(
        &mut self,
        type_param_names: &[InternedString],
        type_param_bounds: &[Vec<InternedString>],
        type_args: &[Type],
        generic_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<()> {
        for (i, bounds) in type_param_bounds.iter().enumerate() {
            if bounds.is_empty() {
                continue;
            }
            let concrete_type = &type_args[i];
            let param_name = &type_param_names[i];

            // Get the TypeId of the concrete type (struct or enum)
            let concrete_type_id = match concrete_type {
                Type::Struct(tid) => Some(*tid),
                Type::Enum(tid) => Some(*tid),
                _ => None,
            };

            for bound_name in bounds {
                // Resolve the bound name to a proto TypeId
                let proto_type_id = self.resolve_bound_proto(bound_name);
                let proto_type_id = match proto_type_id {
                    Some(id) => id,
                    None => {
                        // Check builtin protos (Copy, Eq, Display, Send)
                        return Err(SemanticError::Other(format!(
                            "Proto '{}' not found (used as bound on type parameter '{}' of '{}')",
                            bound_name, param_name, generic_name
                        )));
                    }
                };

                // Check if the concrete type satisfies this proto
                match concrete_type_id {
                    Some(tid) => {
                        if self
                            .check_struct_conformance(
                                tid,
                                &[proto_type_id],
                                &[Vec::new()],
                                line,
                                col,
                            )
                            .is_err()
                        {
                            let type_name = self.type_display_name(concrete_type);
                            return Err(SemanticError::Other(format!(
                                "Type '{}' does not satisfy proto '{}' required by type parameter '{}' of '{}' at line {} column {}",
                                type_name, bound_name, param_name, generic_name, line, col
                            )));
                        }
                    }
                    None => {
                        // Primitive types — check if they have builtin proto conformance
                        // Primitives implicitly satisfy Hash, Eq, and Display protos;
                        // the *orderable* primitives additionally satisfy Ord.
                        let proto_def = self.symbol_table.get_type(proto_type_id);
                        let proto_name: &str = match proto_def {
                            TypeDefinition::Proto(p) => &p.qualified_name,
                            _ => "",
                        };
                        if (proto_name == "Copy" || proto_name.ends_with(".Copy"))
                            && concrete_type.is_copy_treated(&self.symbol_table)
                        {
                            continue;
                        }
                        if matches!(concrete_type, Type::RetainedReference(_)) {
                            if proto_name == "Eq" || proto_name.ends_with(".Eq") {
                                continue;
                            }
                            return Err(SemanticError::Other(format!(
                                "Retained references do not implicitly satisfy '{}'",
                                bound_name
                            )));
                        }
                        let is_builtin_proto = proto_name.ends_with(".Hash")
                            || proto_name == "Hash"
                            || proto_name.ends_with(".Eq")
                            || proto_name == "Eq"
                            || proto_name.ends_with(".Display")
                            || proto_name == "Display";

                        let is_ord_proto = proto_name.ends_with(".Ord") || proto_name == "Ord";
                        let satisfies_ord =
                            is_ord_proto && Self::is_orderable_primitive(concrete_type);

                        if !is_builtin_proto && !satisfies_ord {
                            let type_name = self.type_display_name(concrete_type);
                            return Err(SemanticError::Other(format!(
                                "Type '{}' does not satisfy proto '{}' required by type parameter '{}' of '{}' at line {} column {}",
                                type_name, bound_name, param_name, generic_name, line, col
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// True for the primitives that carry a total order and therefore
    /// implicitly satisfy the builtin `Ord` proto: `int` (and its
    /// fixed-width variants), `float`, and `string`. `bool`, `char` and
    /// `unit` are deliberately excluded — ordering them is not meaningful
    /// for `min`/`max`/`clamp`.
    fn is_orderable_primitive(ty: &Type) -> bool {
        matches!(
            ty,
            Type::Primitive(
                PrimitiveType::Int
                    | PrimitiveType::I8
                    | PrimitiveType::U8
                    | PrimitiveType::I16
                    | PrimitiveType::U16
                    | PrimitiveType::I32
                    | PrimitiveType::U32
                    | PrimitiveType::I64
                    | PrimitiveType::U64
                    | PrimitiveType::Float
                    | PrimitiveType::String
            )
        )
    }

    /// Resolve a bound name to a proto TypeId by searching the symbol table
    fn resolve_bound_proto(&self, name: &str) -> Option<TypeId> {
        for symbol in &self.symbol_table.symbols {
            if symbol.name == name
                && let SymbolKind::Type(type_id) = symbol.kind
                && matches!(
                    self.symbol_table.get_type(type_id),
                    TypeDefinition::Proto(_)
                )
            {
                return Some(type_id);
            }
        }
        None
    }

    /// Get a human-readable name for a type (for error messages)
    fn type_display_name(&self, ty: &Type) -> String {
        match ty {
            Type::Struct(tid) => {
                if let TypeDefinition::Struct(s) = self.symbol_table.get_type(*tid) {
                    s.qualified_name.to_string()
                } else {
                    ty.to_string()
                }
            }
            Type::Enum(tid) => {
                if let TypeDefinition::Enum(e) = self.symbol_table.get_type(*tid) {
                    e.qualified_name.to_string()
                } else {
                    ty.to_string()
                }
            }
            _ => ty.to_string(),
        }
    }
}
