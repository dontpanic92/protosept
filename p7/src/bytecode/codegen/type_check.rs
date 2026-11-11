use crate::ast::Type as ParsedType;
use crate::errors::{SemanticError, SourcePos};
use crate::intern::InternedString;
use crate::semantic::{PrimitiveType, SymbolKind, Type, TypeDefinition, TypeId};

use super::{Generator, SaResult};

impl Generator {
    fn conformance_type_matches(
        &self,
        expected: &Type,
        actual: &Type,
        declared_proto_id: TypeId,
        concrete: &Type,
        accept_base_proto: bool,
    ) -> bool {
        match (expected, actual) {
            (Type::Proto(id), actual)
                if *id == declared_proto_id
                    || (accept_base_proto && self.proto_is_subtype(declared_proto_id, *id)) =>
            {
                actual == concrete
            }
            (Type::ProtoGeneric { base, .. }, actual)
                if *base == declared_proto_id
                    || (accept_base_proto && self.proto_is_subtype(declared_proto_id, *base)) =>
            {
                actual == concrete
            }
            (Type::Reference(expected), Type::Reference(actual))
            | (Type::RefMut(expected), Type::RefMut(actual))
            | (Type::RetainedReference(expected), Type::RetainedReference(actual))
            | (Type::BoxType(expected), Type::BoxType(actual))
            | (Type::Nullable(expected), Type::Nullable(actual)) => self.conformance_type_matches(
                expected,
                actual,
                declared_proto_id,
                concrete,
                accept_base_proto,
            ),
            _ => expected == actual,
        }
    }

    fn type_from_id(&self, type_id: TypeId) -> SaResult<Type> {
        match self.symbol_table.get_type_checked(type_id) {
            Some(TypeDefinition::Struct(_)) => Ok(Type::Struct(type_id)),
            Some(TypeDefinition::Enum(_)) => Ok(Type::Enum(type_id)),
            Some(TypeDefinition::Proto(_)) => Ok(Type::Proto(type_id)),
            None => Err(SemanticError::Other(format!(
                "Type id {} not found in symbol table",
                type_id
            ))),
        }
    }

    pub(super) fn resolve_qualified_type_name(
        &mut self,
        name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<Type> {
        // Check if the full qualified name already exists in the symbol table
        // (handles synthetic names from monomorphization like "mod.types.Foo")
        if let Some(existing) = self.symbol_table.find_symbol_by_qualified_name(name)
            && let SymbolKind::Type(type_id) = existing.kind
        {
            return self.type_from_id(type_id);
        }

        let mut parts = name.split('.').collect::<Vec<_>>();
        if parts.len() < 2 {
            return Err(SemanticError::TypeNotFound {
                name: name.to_string(),
                pos: SourcePos::at(line, col),
            });
        }

        let module_alias = parts.remove(0).to_string();
        let member_name = parts.join(".");

        let symbol_id = self
            .symbol_table
            .find_symbol_in_scope(&module_alias)
            .ok_or_else(|| SemanticError::TypeNotFound {
                name: name.to_string(),
                pos: SourcePos::at(line, col),
            })?;

        let symbol =
            self.symbol_table
                .get_symbol(symbol_id)
                .ok_or_else(|| SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                })?;

        let module_id = match symbol.kind {
            SymbolKind::Module(module_id) => module_id,
            _ => {
                return Err(SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                });
            }
        };

        let module_path = self
            .symbol_table
            .get_module(module_id)
            .map(|m| m.path.clone())
            .ok_or_else(|| SemanticError::TypeNotFound {
                name: name.to_string(),
                pos: SourcePos::at(line, col),
            })?;

        let module = self
            .imported_modules
            .get(&module_path)
            .cloned()
            .ok_or_else(|| SemanticError::TypeNotFound {
                name: name.to_string(),
                pos: SourcePos::at(line, col),
            })?;

        if module_path == "std.ffi"
            && let Some(primitive) =
                crate::semantic::SymbolTable::to_ffi_primitive_type(&member_name)
        {
            let root = module
                .symbols
                .first()
                .ok_or_else(|| SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                })?;
            let child_id = root.children.get(member_name.as_str()).ok_or_else(|| {
                SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                }
            })?;
            let member = module.symbols.get(*child_id as usize).ok_or_else(|| {
                SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                }
            })?;
            if self.imported_symbol_is_public(&module, member) {
                return Ok(primitive);
            }
        }

        let (imported_type_id, qualified_name) = {
            let root = module
                .symbols
                .first()
                .ok_or_else(|| SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                })?;

            let child_id = root.children.get(member_name.as_str()).ok_or_else(|| {
                SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                }
            })?;

            let member = module.symbols.get(*child_id as usize).ok_or_else(|| {
                SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                }
            })?;

            if !self.imported_symbol_is_public(&module, member) {
                return Err(SemanticError::TypeNotFound {
                    name: name.to_string(),
                    pos: SourcePos::at(line, col),
                });
            }

            match member.kind {
                SymbolKind::Type(type_id) => (type_id, member.qualified_name.clone()),
                _ => {
                    return Err(SemanticError::TypeNotFound {
                        name: name.to_string(),
                        pos: SourcePos::at(line, col),
                    });
                }
            }
        };

        if let Some(existing_symbol) = self
            .symbol_table
            .find_symbol_by_qualified_name(&qualified_name)
            && let SymbolKind::Type(existing_type_id) = existing_symbol.kind
        {
            return self.type_from_id(existing_type_id);
        }

        let mut type_map = std::collections::HashMap::new();
        let new_type_id = self.import_type_from_module(&module, imported_type_id, &mut type_map)?;

        let new_symbol = crate::semantic::Symbol::new(
            qualified_name.clone(),
            qualified_name.clone(),
            SymbolKind::Type(new_type_id),
        );
        self.symbol_table.insert_symbol(new_symbol);

        self.type_from_id(new_type_id)
    }

    pub(super) fn types_compatible(&self, actual: &Type, expected: &Type) -> bool {
        // Direct equality
        if actual == expected {
            return true;
        }

        // Handle references
        match (actual, expected) {
            (Type::RetainedReference(a), Type::RetainedReference(e))
            | (Type::BoxType(a), Type::RetainedReference(e))
            | (Type::RetainedReference(a), Type::RefMut(e))
            | (Type::RetainedReference(a), Type::Reference(e))
            | (Type::BoxType(a), Type::RefMut(e))
            | (Type::BoxType(a), Type::Reference(e)) => return a == e,
            (Type::Reference(a), Type::Reference(e)) => {
                if a == e {
                    return true;
                }
                // `ref<T> -> ref<P>` when T conforms to P (§18.5, §18.6).
                if self.inner_type_conforms_to_proto(a, e) {
                    return true;
                }
                return false;
            }
            (Type::BoxType(a), Type::BoxType(e)) => {
                if a == e {
                    return true;
                }
                // `box<T> -> box<P>` when T conforms to P (§18.5, §18.6).
                if self.inner_type_conforms_to_proto(a, e) {
                    return true;
                }
                return false;
            }
            (Type::HandleType(a), Type::HandleType(e)) => {
                if a == e {
                    return true;
                }
                // `handle<T> -> handle<P>` when T conforms to P, mirroring
                // `box<T> -> box<P>` (§18.5, §18.6).
                if self.inner_type_conforms_to_proto(a, e) {
                    return true;
                }
                return false;
            }
            // `refmut<T>` is a subtype of `ref<T>` and of `refmut<T>` (one-way).
            (Type::RefMut(a), Type::RefMut(e)) => return a == e,
            (Type::RefMut(a), Type::Reference(e)) => {
                if a == e {
                    return true;
                }
                if self.inner_type_conforms_to_proto(a, e) {
                    return true;
                }
                return false;
            }
            _ => {}
        }

        // NOTE: there is deliberately no implicit `int -> float` arm here.
        // Spec §15.1.2 permits that promotion only "in arithmetic/comparison",
        // which is implemented in `expression/operations.rs` and *does* convert.
        // Accepting it at checking sites (annotated bindings, arguments, struct
        // fields, array elements) used to be allowed here while codegen emitted
        // the integer unchanged, so a raw `Data::Int` reached a `float` slot and
        // failed later at whatever first inspected it
        // (`display.float expected float, found Int(3)`). Everywhere else an
        // explicit `x as float` is required.

        // Allow implicit `T -> ?T` widening at checking/expected-type sites (spec §3.5/§15.2).
        // Non-nullable values may flow into a nullable expected type when the inner type
        // matches. Codegen for the widening lives in
        // generate_expression_with_expected_type, which emits `WrapNullable`.
        if let Type::Nullable(inner) = expected
            && !matches!(actual, Type::Nullable(_))
            && self.types_compatible(actual, inner)
        {
            return true;
        }

        false
    }

    /// Return true when `actual_inner` conforms to, or inherits from, the
    /// proto in `expected_inner`.
    fn inner_type_conforms_to_proto(&self, actual_inner: &Type, expected_inner: &Type) -> bool {
        let proto_id = match expected_inner {
            Type::Proto(proto_id) => *proto_id,
            Type::ProtoGeneric { base, .. } => *base,
            _ => return false,
        };
        match actual_inner {
            Type::Struct(type_id) => match self.symbol_table.types.get(*type_id as usize) {
                Some(TypeDefinition::Struct(s)) => s.conforming_to.contains(&proto_id),
                _ => false,
            },
            Type::Enum(type_id) => match self.symbol_table.types.get(*type_id as usize) {
                Some(TypeDefinition::Enum(e)) => e.conforming_to.contains(&proto_id),
                _ => false,
            },
            Type::Proto(actual_id) => self.proto_is_subtype(*actual_id, proto_id),
            Type::ProtoGeneric { base, .. } => self.proto_is_subtype(*base, proto_id),
            _ => false,
        }
    }

    pub(super) fn proto_is_subtype(&self, actual: TypeId, expected: TypeId) -> bool {
        if actual == expected {
            return true;
        }
        let mut pending = vec![actual];
        let mut seen = std::collections::HashSet::new();
        while let Some(current) = pending.pop() {
            if !seen.insert(current) {
                continue;
            }
            let Some(TypeDefinition::Proto(proto)) = self.symbol_table.types.get(current as usize)
            else {
                continue;
            };
            for &base in &proto.bases {
                if base == expected {
                    return true;
                }
                pending.push(base);
            }
        }
        false
    }

    pub(super) fn foreign_proto_tag(&self, proto_id: TypeId) -> Option<&str> {
        let TypeDefinition::Proto(proto) = self.symbol_table.types.get(proto_id as usize)? else {
            return None;
        };
        proto.foreign_type_tag.as_deref()
    }

    /// §7.3: a borrowed view is non-escapable, so `array<ref<T>>` /
    /// `array<refmut<T>>` are ERROR. Until `type_to_parsed_type` became total
    /// this was masked: the element type failed to round-trip and surfaced as
    /// a misleading `TypeNotFound` from the first array-method call instead.
    fn reject_borrowed_array_element(&self, element: &Type, parsed: &ParsedType) -> SaResult<()> {
        if !self.type_contains_ref(element) {
            return Ok(());
        }
        let (line, col) = parsed_type_pos(parsed);
        Err(SemanticError::Other(format!(
            "Array element type cannot be a borrowed view '{}' - borrowed views are non-escapable and cannot be stored in an array at line {} column {}",
            element.to_string(),
            line,
            col
        )))
    }

    pub(super) fn get_semantic_type(&mut self, parsed_type: &ParsedType) -> SaResult<Type> {
        match parsed_type {
            ParsedType::Identifier(identifier) => {
                if identifier.name.contains('.') {
                    return self.resolve_qualified_type_name(
                        &identifier.name,
                        identifier.line,
                        identifier.col,
                    );
                }

                if let Some(bound) = self.active_type_bindings.get(&identifier.name) {
                    return Ok(bound.clone());
                }

                if let Some(ty) = self.symbol_table.find_type_in_scope(&identifier.name) {
                    Ok(ty)
                } else {
                    Err(SemanticError::TypeNotFound {
                        name: identifier.name.to_string(),
                        pos: identifier.pos(),
                    })
                }
            }
            ParsedType::Reference(r) => {
                let ty = self.get_semantic_type(r)?;
                Ok(Type::Reference(Box::new(ty)))
            }
            ParsedType::RefMut(r) => {
                let ty = self.get_semantic_type(r)?;
                Ok(Type::RefMut(Box::new(ty)))
            }
            ParsedType::RetainedReference(inner) => {
                let ty = self.get_semantic_type(inner)?;
                if self.type_contains_ref(&ty) {
                    return Err(SemanticError::Other(
                        "A retained reference cannot contain a non-escapable borrowed view".into(),
                    ));
                }
                Ok(Type::RetainedReference(Box::new(ty)))
            }
            ParsedType::Array(a) => {
                let ty = self.get_semantic_type(a)?;
                self.reject_borrowed_array_element(&ty, a)?;
                Ok(Type::Array(Box::new(ty)))
            }
            ParsedType::Nullable(n) => {
                let ty = self.get_semantic_type(n)?;
                Ok(Type::Nullable(Box::new(ty)))
            }
            ParsedType::Generic { base, type_args } => {
                // Handle box<T> specially (builtin generic type)
                if base.name == "box" {
                    if type_args.len() != 1 {
                        return Err(SemanticError::Other(format!(
                            "box<T> requires exactly one type argument, found {} at line {} column {}",
                            type_args.len(),
                            base.line,
                            base.col
                        )));
                    }
                    let inner_ty = self.get_semantic_type(&type_args[0])?;
                    if self.type_contains_ref(&inner_ty) {
                        return Err(SemanticError::Other(
                            "Cannot store a non-escapable borrowed view in box<T>".into(),
                        ));
                    }
                    return Ok(Type::BoxType(Box::new(inner_ty)));
                }

                // Handle handle<T> specially (builtin generic type). Distinct
                // from box<T>: a `handle<T>` is a persistent, non-owning
                // foreign identity (see `Type::HandleType`) and must never
                // alias `Type::BoxType`.
                if base.name == "handle" {
                    if type_args.len() != 1 {
                        return Err(SemanticError::Other(format!(
                            "handle<T> requires exactly one type argument, found {} at line {} column {}",
                            type_args.len(),
                            base.line,
                            base.col
                        )));
                    }
                    let inner_ty = self.get_semantic_type(&type_args[0])?;
                    return Ok(Type::HandleType(Box::new(inner_ty)));
                }

                // Handle array<T> specially (builtin generic type)
                if base.name == "array" {
                    if type_args.len() != 1 {
                        return Err(SemanticError::Other(format!(
                            "array<T> requires exactly one type argument, found {} at line {} column {}",
                            type_args.len(),
                            base.line,
                            base.col
                        )));
                    }
                    let inner_ty = self.get_semantic_type(&type_args[0])?;
                    self.reject_borrowed_array_element(&inner_ty, &type_args[0])?;
                    return Ok(Type::Array(Box::new(inner_ty)));
                }

                // Handle HashMap<K, V> specially (builtin generic type)
                if base.name == "HashMap" {
                    if type_args.len() != 2 {
                        return Err(SemanticError::Other(format!(
                            "HashMap<K, V> requires exactly two type arguments, found {} at line {} column {}",
                            type_args.len(),
                            base.line,
                            base.col
                        )));
                    }
                    let key_ty = self.get_semantic_type(&type_args[0])?;
                    let val_ty = self.get_semantic_type(&type_args[1])?;
                    if self.type_contains_ref(&key_ty) || self.type_contains_ref(&val_ty) {
                        return Err(SemanticError::Other(
                            "HashMap cannot contain a non-escapable borrowed view".into(),
                        ));
                    }
                    return Ok(Type::Map(Box::new(key_ty), Box::new(val_ty)));
                }

                // Implement proper generic type resolution with monomorphization

                // First, find the base generic type
                let base_type = if base.name.contains('.') {
                    self.resolve_qualified_type_name(&base.name, base.line, base.col)?
                } else {
                    self.require_type_from_identifier(base)?
                };

                // Resolve all type arguments
                let resolved_type_args = self.resolve_type_args(type_args)?;

                // For now, only handle struct and enum monomorphization
                match base_type {
                    Type::Struct(base_type_id) => self.monomorphize_struct(
                        base_type_id,
                        resolved_type_args,
                        &base.name,
                        base.line,
                        base.col,
                    ),
                    Type::Enum(base_type_id) => self.monomorphize_enum(
                        base_type_id,
                        resolved_type_args,
                        &base.name,
                        base.line,
                        base.col,
                    ),
                    Type::Proto(base_type_id) => {
                        let expected = match self.symbol_table.types.get(base_type_id as usize) {
                            Some(TypeDefinition::Proto(p)) => p.type_parameters.len(),
                            _ => 0,
                        };
                        if expected != resolved_type_args.len() {
                            return Err(SemanticError::Other(format!(
                                "proto '{}' expects {} type argument(s), found {} at line {} column {}",
                                base.name,
                                expected,
                                resolved_type_args.len(),
                                base.line,
                                base.col
                            )));
                        }
                        Ok(Type::ProtoGeneric {
                            base: base_type_id,
                            args: resolved_type_args,
                        })
                    }
                    _ => {
                        // For non-struct/enum types, just return the base type for now
                        // TODO: implement monomorphization for other types if needed
                        Ok(base_type)
                    }
                }
            }
            ParsedType::Function {
                param_types,
                return_type,
            } => {
                let params = param_types
                    .iter()
                    .map(|pt| self.get_semantic_type(pt))
                    .collect::<SaResult<Vec<Type>>>()?;
                let ret = self.get_semantic_type(return_type)?;
                Ok(Type::Function {
                    params,
                    return_type: Box::new(ret),
                })
            }
            ParsedType::Tuple(elements) => {
                let resolved = elements
                    .iter()
                    .map(|t| self.get_semantic_type(t))
                    .collect::<SaResult<Vec<Type>>>()?;
                Ok(Type::Tuple(resolved))
            }
        }
    }

    /// Check that a struct/enum conforms to every declared protocol entry.
    ///
    /// `conforming_to` and `conforming_to_args` are parallel — entry `i`
    /// represents `[proto_id, args]`. For generic protos, the proto's
    /// `method_templates` (in parsed-AST form) are walked, each `T`/`Iter`
    /// type-parameter occurrence is substituted with the matching arg, then
    /// `get_semantic_type` converts the substituted shape to a checking
    /// signature. For non-generic protos the args slice is empty and we
    /// fall through to the existing eagerly-resolved `proto.methods`.
    pub(super) fn check_struct_conformance(
        &mut self,
        type_id: TypeId,
        conforming_to: &[TypeId],
        conforming_to_args: &[Vec<Type>],
        line: usize,
        col: usize,
    ) -> SaResult<()> {
        // Get the type definition (struct or enum)
        let (type_name, qualified_name, concrete_type) =
            match &self.symbol_table.types[type_id as usize] {
                TypeDefinition::Struct(s) => {
                    ("Struct", s.qualified_name.clone(), Type::Struct(type_id))
                }
                TypeDefinition::Enum(e) => ("Enum", e.qualified_name.clone(), Type::Enum(type_id)),
                TypeDefinition::Proto(_) => {
                    return Err(SemanticError::Other(
                        "Expected struct or enum type".to_string(),
                    ));
                }
            };

        for (entry_idx, &proto_id) in conforming_to.iter().enumerate() {
            let empty_args: Vec<Type> = Vec::new();
            let proto_args = conforming_to_args.get(entry_idx).unwrap_or(&empty_args);

            // Build the specialized method-signature list for this proto.
            // For generic protos we substitute `method_templates`; for
            // non-generic protos `methods` is the source of truth.
            let (proto_qualified_name, expected_methods): (
                InternedString,
                Vec<(InternedString, Vec<Type>, Option<Type>)>,
            ) = {
                let proto = match &self.symbol_table.types[proto_id as usize] {
                    TypeDefinition::Proto(p) => p,
                    _ => return Err(SemanticError::Other("Expected proto type".to_string())),
                };

                if proto.type_parameters.is_empty() {
                    (proto.qualified_name.clone(), proto.methods.clone())
                } else {
                    let templates = proto.method_templates.clone();
                    let type_params = proto.type_parameters.clone();
                    let qname = proto.qualified_name.clone();

                    // Build substitution from type param name → ParsedType.
                    // Also map `Self` to the proto's qualified name so that
                    // receiver shortcuts like `box self` (parsed as `box<Self>`)
                    // resolve back to the base proto when the template is
                    // re-checked at each conformance site.
                    let proto_qualified_for_self = proto.qualified_name.clone();
                    let mut substitution: std::collections::HashMap<
                        InternedString,
                        crate::ast::Type,
                    > = type_params
                        .iter()
                        .zip(proto_args.iter())
                        .map(|(name, arg)| (name.clone(), self.type_to_parsed_type(arg)))
                        .collect();
                    substitution.insert(
                        InternedString::from("Self"),
                        crate::ast::Type::Identifier(crate::ast::Identifier {
                            name: proto_qualified_for_self,
                            line: 0,
                            col: 0,
                        }),
                    );

                    let mut resolved = Vec::with_capacity(templates.len());
                    for (mname, params, return_ty) in templates {
                        let mut resolved_params = Vec::with_capacity(params.len());
                        for p in &params {
                            let substituted = self.substitute_parsed_type(p, &substitution);
                            resolved_params.push(self.get_semantic_type(&substituted)?);
                        }
                        let resolved_ret = match return_ty {
                            Some(ref r) => {
                                let substituted = self.substitute_parsed_type(r, &substitution);
                                Some(self.get_semantic_type(&substituted)?)
                            }
                            None => None,
                        };
                        resolved.push((mname, resolved_params, resolved_ret));
                    }
                    (qname, resolved)
                }
            };

            for (method_name, param_types, return_type) in &expected_methods {
                let is_operator_proto = matches!(
                    proto_qualified_name.rsplit('.').next(),
                    Some("BitAnd" | "BitOr" | "BitXor")
                );
                let type_method = self.find_type_method(type_id, method_name);

                if type_method.is_none() {
                    return Err(SemanticError::Other(format!(
                        "{} '{}' does not implement required method '{}' from protocol '{}' at line {} column {}",
                        type_name, qualified_name, method_name, proto_qualified_name, line, col
                    )));
                }

                let (method_params, method_return_type) = type_method.unwrap();

                if method_params.len() != param_types.len() {
                    return Err(SemanticError::Other(format!(
                        "Method '{}' in {} '{}' has {} parameters, but protocol '{}' requires {} parameters at line {} column {}",
                        method_name,
                        type_name,
                        qualified_name,
                        method_params.len(),
                        proto_qualified_name,
                        param_types.len(),
                        line,
                        col
                    )));
                }

                for (i, (expected_type, actual_type)) in
                    param_types.iter().zip(method_params.iter()).enumerate()
                {
                    let matches = if i == 0 {
                        self.conformance_type_matches(
                            expected_type,
                            actual_type,
                            proto_id,
                            &concrete_type,
                            true,
                        )
                    } else if is_operator_proto {
                        self.conformance_type_matches(
                            expected_type,
                            actual_type,
                            proto_id,
                            &concrete_type,
                            false,
                        )
                    } else {
                        expected_type == actual_type
                    };
                    if !matches {
                        return Err(SemanticError::Other(format!(
                            "Method '{}' in {} '{}' has parameter {} with type '{}', but protocol '{}' requires type '{}' at line {} column {}",
                            method_name,
                            type_name,
                            qualified_name,
                            i,
                            self.type_to_string(actual_type),
                            proto_qualified_name,
                            self.type_to_string(expected_type),
                            line,
                            col
                        )));
                    }
                }

                match (return_type, method_return_type) {
                    (Some(expected), Some(actual)) => {
                        let expected_is_unit =
                            matches!(expected, Type::Primitive(PrimitiveType::Unit));
                        let actual_is_unit = matches!(actual, Type::Primitive(PrimitiveType::Unit));

                        if expected_is_unit && actual_is_unit {
                        } else if !(if is_operator_proto {
                            self.conformance_type_matches(
                                expected,
                                &actual,
                                proto_id,
                                &concrete_type,
                                false,
                            )
                        } else {
                            expected == &actual
                        }) {
                            return Err(SemanticError::Other(format!(
                                "Method '{}' in {} '{}' returns type '{}', but protocol '{}' requires return type '{}' at line {} column {}",
                                method_name,
                                type_name,
                                qualified_name,
                                self.type_to_string(&actual),
                                proto_qualified_name,
                                self.type_to_string(expected),
                                line,
                                col
                            )));
                        }
                    }
                    (Some(expected), None) => {
                        if !matches!(expected, Type::Primitive(PrimitiveType::Unit)) {
                            return Err(SemanticError::Other(format!(
                                "Method '{}' in {} '{}' returns nothing, but protocol '{}' requires return type '{}' at line {} column {}",
                                method_name,
                                type_name,
                                qualified_name,
                                proto_qualified_name,
                                self.type_to_string(expected),
                                line,
                                col
                            )));
                        }
                    }
                    (None, Some(actual)) => {
                        if !matches!(actual, Type::Primitive(PrimitiveType::Unit)) {
                            return Err(SemanticError::Other(format!(
                                "Method '{}' in {} '{}' returns type '{}', but protocol '{}' expects no return type at line {} column {}",
                                method_name,
                                type_name,
                                qualified_name,
                                self.type_to_string(&actual),
                                proto_qualified_name,
                                line,
                                col
                            )));
                        }
                    }
                    (None, None) => {}
                }
            }
        }

        Ok(())
    }

    /// Find a method in a type (struct or enum) by name and return its signature
    pub(super) fn find_type_method(
        &self,
        type_id: TypeId,
        method_name: &str,
    ) -> Option<(Vec<Type>, Option<Type>)> {
        // Search for a function with the qualified name type_name.method_name
        let qualified_name = match &self.symbol_table.types[type_id as usize] {
            TypeDefinition::Struct(s) => s.qualified_name.clone(),
            TypeDefinition::Enum(e) => e.qualified_name.clone(),
            TypeDefinition::Proto(_) => return None,
        };

        let qualified_method_name = format!("{}.{}", qualified_name, method_name);

        // Look through all symbols to find the method
        for symbol in &self.symbol_table.symbols {
            if symbol.qualified_name == qualified_method_name
                && let SymbolKind::Function { func_id, .. } = symbol.kind
            {
                // Get the function from the functions table
                let func = self.symbol_table.get_function(func_id);
                // Proto methods have return_type as Option<Type>, but Function has return_type as Type
                // Convert Type::Primitive(Unit) to None for consistency
                let return_type = if func.return_type == Type::Primitive(PrimitiveType::Unit) {
                    None
                } else {
                    Some(func.return_type.clone())
                };
                return Some((func.params.clone(), return_type));
            }
        }

        None
    }

    /// Helper to convert a type to a string for error messages
    pub(super) fn type_to_string(&self, ty: &Type) -> String {
        match ty {
            Type::Primitive(p) => format!("{:?}", p).to_lowercase(),
            Type::Array(inner) => format!("array<{}>", self.type_to_string(inner)),
            Type::Reference(inner) => format!("ref {}", self.type_to_string(inner)),
            Type::RefMut(inner) => format!("refmut {}", self.type_to_string(inner)),
            Type::RetainedReference(inner) => format!("&{}", self.type_to_string(inner)),
            Type::Struct(id) => {
                // Check bounds to handle type IDs from imported modules
                if let Some(TypeDefinition::Struct(s)) = self.symbol_table.types.get(*id as usize) {
                    s.qualified_name.to_string()
                } else {
                    format!("struct#{}", id)
                }
            }
            Type::Enum(id) => {
                // Check bounds to handle type IDs from imported modules
                if let Some(TypeDefinition::Enum(e)) = self.symbol_table.types.get(*id as usize) {
                    e.qualified_name.to_string()
                } else {
                    format!("enum#{}", id)
                }
            }
            Type::Proto(id) => {
                // Check bounds to handle type IDs from imported modules
                if let Some(TypeDefinition::Proto(p)) = self.symbol_table.types.get(*id as usize) {
                    p.qualified_name.to_string()
                } else {
                    format!("proto#{}", id)
                }
            }
            Type::ProtoGeneric { base, args } => {
                let base_name = if let Some(TypeDefinition::Proto(p)) =
                    self.symbol_table.types.get(*base as usize)
                {
                    p.qualified_name.to_string()
                } else {
                    format!("proto#{}", base)
                };
                let args_str: Vec<String> = args.iter().map(|a| self.type_to_string(a)).collect();
                format!("{}<{}>", base_name, args_str.join(", "))
            }
            Type::BoxType(inner) => format!("box<{}>", self.type_to_string(inner)),
            Type::HandleType(inner) => format!("handle<{}>", self.type_to_string(inner)),
            Type::Nullable(inner) => format!("?{}", self.type_to_string(inner)),
            Type::Function {
                params,
                return_type,
            } => {
                let param_strs: Vec<String> =
                    params.iter().map(|p| self.type_to_string(p)).collect();
                format!(
                    "fn({}) -> {}",
                    param_strs.join(", "),
                    self.type_to_string(return_type)
                )
            }
            Type::Tuple(elements) => {
                let elem_strs: Vec<String> =
                    elements.iter().map(|t| self.type_to_string(t)).collect();
                format!("({})", elem_strs.join(", "))
            }
            Type::Map(k, v) => {
                format!(
                    "HashMap<{}, {}>",
                    self.type_to_string(k),
                    self.type_to_string(v)
                )
            }
        }
    }
}

/// Best-effort source position for a parsed type: only identifiers and generic
/// bases carry one, so structural forms report the position of the first
/// identifier they contain.
fn parsed_type_pos(parsed: &ParsedType) -> (usize, usize) {
    match parsed {
        ParsedType::Identifier(ident) => (ident.line, ident.col),
        ParsedType::Generic { base, .. } => (base.line, base.col),
        ParsedType::Reference(inner)
        | ParsedType::RefMut(inner)
        | ParsedType::RetainedReference(inner)
        | ParsedType::Array(inner)
        | ParsedType::Nullable(inner) => parsed_type_pos(inner),
        ParsedType::Function { param_types, .. } => {
            param_types.first().map(parsed_type_pos).unwrap_or((0, 0))
        }
        ParsedType::Tuple(elements) => elements.first().map(parsed_type_pos).unwrap_or((0, 0)),
    }
}
