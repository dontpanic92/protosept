use crate::ast::{
    Attribute, EnumVariant, FunctionDeclaration, Identifier, Pattern, ProtoMethod, StructField,
    StructMethod, TypeParameter,
};
use crate::bytecode::Module;
use crate::errors::SemanticError;
use crate::errors::SourcePos;
use crate::intern::InternedString;
use crate::{
    ast::{Expression, Statement},
    semantic::{
        Enum, PrimitiveType, Proto, Struct, Symbol, SymbolKind, Type, TypeDefinition, TypeId,
    },
};

use super::{Generator, SaResult};

impl Generator {
    pub(super) fn generate_statement(&mut self, statement: Statement) -> SaResult<Type> {
        match statement {
            Statement::Let {
                is_pub,
                is_mutable,
                identifier,
                type_annotation,
                expression,
            } => self.generate_let(is_pub, is_mutable, identifier, type_annotation, expression),
            Statement::LetDestructure {
                is_mutable,
                pattern,
                expression,
            } => self.generate_let_destructure(is_mutable, pattern, expression),
            Statement::Expression(expression) => self.generate_expression(expression),
            Statement::ExpressionStatement(expression) => {
                self.generate_expression_statement(expression)
            }
            Statement::FunctionDeclaration(declaration) => self.generate_function_decl(declaration),
            Statement::Throw(expression) => self.generate_throw(expression),
            Statement::EnumDeclaration {
                is_pub,
                name,
                attributes,
                conformance,
                type_parameters,
                values,
                methods,
            } => self.generate_enum_decl(
                is_pub,
                name,
                attributes,
                conformance,
                type_parameters,
                values,
                methods,
            ),
            Statement::StructDeclaration {
                is_pub,
                name,
                attributes,
                conformance,
                type_parameters,
                fields,
                methods,
            } => self.generate_struct_decl(
                is_pub,
                name,
                attributes,
                conformance,
                type_parameters,
                fields,
                methods,
            ),
            Statement::ProtoDeclaration {
                is_pub,
                name,
                attributes,
                bases,
                type_parameters,
                methods,
            } => {
                self.generate_proto_decl(is_pub, name, attributes, bases, type_parameters, methods)
            }
            Statement::Return { expression, pos } => {
                self.generate_return(expression.map(|expr| *expr), pos)
            }
            Statement::Import { module_path, alias } => self.generate_import(module_path, alias),
        }
    }

    /// Codegen for a discarding expression-statement (`expr;`).
    ///
    /// Evaluates the expression, then:
    /// - if the static result type is non-Unit, emits `Pop` to keep the
    ///   stack balanced so that authors can write bare calls like
    ///   `ui.text(...)` without `let _ = ...`;
    /// - if the expression's call resolves to a function/method tagged
    ///   `#[must_use]` and its result type is non-Unit, raises a
    ///   `SemanticError::DiscardedMustUseValue` instead of silently
    ///   popping.
    ///
    /// Always returns `Unit` because a discarding statement has no
    /// observable value.
    fn generate_expression_statement(&mut self, expression: Expression) -> SaResult<Type> {
        let pos = expression.source_pos();
        let must_use = self.expression_is_must_use_call(&expression);
        let ty = self.generate_expression(expression)?;
        if ty == Type::Primitive(PrimitiveType::Unit) {
            return Ok(Type::Primitive(PrimitiveType::Unit));
        }
        if must_use {
            return Err(SemanticError::DiscardedMustUseValue {
                ty: format!("{:?}", ty),
                pos,
            });
        }
        self.builder.pop();
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    /// Returns true if `expression` is a direct call (`f(...)`) whose
    /// resolved callee carries the `#[must_use]` attribute. Method calls
    /// and indirect callees are not yet inspected — that lands with the
    /// follow-up IDL plumbing.
    fn expression_is_must_use_call(&self, expression: &Expression) -> bool {
        let Expression::FunctionCall(call) = expression else {
            return false;
        };
        let Expression::Identifier(ident) = call.callee.as_ref() else {
            return false;
        };
        let Some(sym_id) = self.symbol_table.find_symbol_in_scope(&ident.name) else {
            return false;
        };
        let Some(sym) = self.symbol_table.get_symbol(sym_id) else {
            return false;
        };
        let Some(func_id) = sym.get_func_id() else {
            return false;
        };
        let func = self.symbol_table.get_function(func_id);
        func.attributes.iter().any(|a| a.name.name == "must_use")
    }

    fn generate_let(
        &mut self,
        is_pub: bool,
        is_mutable: bool,
        identifier: Identifier,
        type_annotation: Option<crate::ast::Type>,
        expression: Expression,
    ) -> SaResult<Type> {
        // pub let is only valid at module level (handled by generate() before calling generate_statement)
        if is_pub {
            return Err(SemanticError::Other(format!(
                "'pub' on let binding '{}' is only allowed at module level",
                identifier.name
            )));
        }

        // Check if this expression involves a move (before consuming it)
        let move_info = self.compute_move_info(&expression);

        // Pre-compute expected type from annotation for type inference
        let expected_type = if let Some(ref annotation) = type_annotation {
            Some(self.get_semantic_type(annotation)?)
        } else {
            None
        };

        let inferred_ty =
            self.generate_expression_with_expected_type(expression, expected_type.as_ref())?;

        // Mark variable as moved if needed
        if let Some((id, is_param)) = move_info {
            if is_param {
                self.mark_param_moved(id);
            } else {
                self.mark_variable_moved(id);
            }
        }

        // Validate type annotation if provided
        let final_ty = if let Some(annotated_ty) = expected_type {
            // Check if inferred type is compatible with annotation
            if !self.types_compatible(&inferred_ty, &annotated_ty) {
                return Err(SemanticError::TypeMismatch {
                    lhs: format!("inferred type {}", inferred_ty.to_string()),
                    rhs: format!("annotated type {}", annotated_ty.to_string()),
                    pos: identifier.pos(),
                });
            }

            // Use the annotated type (which may be more specific, e.g., float when int was inferred)
            annotated_ty
        } else {
            inferred_ty
        };

        let var_id = self
            .local_scope
            .as_mut()
            .unwrap()
            .add_variable(identifier.name.clone(), final_ty, is_mutable)
            .map_err(|_| SemanticError::VariableOutsideFunction {
                name: identifier.name.to_string(),
                pos: identifier.pos(),
            })?;

        self.builder.initvar(var_id);
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    fn generate_let_destructure(
        &mut self,
        is_mutable: bool,
        pattern: Pattern,
        expression: Expression,
    ) -> SaResult<Type> {
        match &pattern {
            Pattern::StructPattern {
                struct_name,
                field_patterns,
            } => {
                let struct_type_id = match self.require_type_from_identifier(struct_name)? {
                    Type::Struct(id) => id,
                    _ => {
                        return Err(SemanticError::TypeMismatch {
                            lhs: "Struct type".to_string(),
                            rhs: format!("'{}' is not a struct", struct_name.name),
                            pos: struct_name.pos(),
                        });
                    }
                };

                let struct_def = match self.symbol_table.get_type(struct_type_id) {
                    TypeDefinition::Struct(s) => s.clone(),
                    _ => {
                        return Err(SemanticError::Other(
                            "Expected struct type definition".to_string(),
                        ));
                    }
                };

                if field_patterns.len() != struct_def.fields.len() {
                    return Err(SemanticError::TypeMismatch {
                        lhs: format!(
                            "{} fields in struct '{}'",
                            struct_def.fields.len(),
                            struct_name.name
                        ),
                        rhs: format!("{} patterns provided", field_patterns.len()),
                        pos: struct_name.pos(),
                    });
                }

                // Generate RHS expression (pushes struct value on stack)
                self.generate_destructure_source(expression)?;

                // Extract and bind each field
                for (field_idx, sub_pat) in field_patterns.iter().enumerate() {
                    if !sub_pat.is_wildcard()
                        && let Pattern::Identifier(id) = sub_pat
                    {
                        let (field_name, field_ty) = struct_def.fields[field_idx].clone();
                        self.ensure_struct_field_visible(
                            &struct_def,
                            field_idx,
                            &field_name,
                            id.line,
                            id.col,
                        )?;
                        // Dup for all but nothing extra needed
                        self.builder.dup();
                        self.builder.ldfield(field_idx as u32);
                        self.emit_value_copy(&field_ty);
                        let var_id = self
                            .local_scope
                            .as_mut()
                            .unwrap()
                            .add_variable(id.name.clone(), field_ty, is_mutable)
                            .map_err(|_| SemanticError::VariableOutsideFunction {
                                name: id.name.to_string(),
                                pos: id.pos(),
                            })?;
                        self.builder.initvar(var_id);
                    }
                }

                // Pop the struct value from the stack
                self.builder.pop();

                Ok(Type::Primitive(PrimitiveType::Unit))
            }

            Pattern::EnumVariant {
                enum_name,
                variant_name,
                sub_patterns,
            } => {
                // Try direct lookup, then qualified name for cross-module types
                let resolved_type = self.require_type_from_identifier(enum_name).or_else(|_| {
                    let qualified = format!("{}.{}", enum_name.name, variant_name.name);
                    self.resolve_qualified_type_name(&qualified, enum_name.line, enum_name.col)
                })?;

                match resolved_type {
                    Type::Struct(struct_type_id) => {
                        // Cross-module struct destructuring: let types.Pos(r, c) = expr
                        let struct_def = match self.symbol_table.get_type(struct_type_id) {
                            TypeDefinition::Struct(s) => s.clone(),
                            _ => {
                                return Err(SemanticError::Other(
                                    "Expected struct type definition".to_string(),
                                ));
                            }
                        };

                        if sub_patterns.len() != struct_def.fields.len() {
                            return Err(SemanticError::TypeMismatch {
                                lhs: format!(
                                    "{} fields in struct '{}'",
                                    struct_def.fields.len(),
                                    struct_def.qualified_name
                                ),
                                rhs: format!("{} patterns provided", sub_patterns.len()),
                                pos: enum_name.pos(),
                            });
                        }

                        self.generate_destructure_source(expression)?;

                        for (field_idx, sub_pat) in sub_patterns.iter().enumerate() {
                            if !sub_pat.is_wildcard()
                                && let Pattern::Identifier(id) = sub_pat
                            {
                                let (field_name, field_ty) = struct_def.fields[field_idx].clone();
                                self.ensure_struct_field_visible(
                                    &struct_def,
                                    field_idx,
                                    &field_name,
                                    id.line,
                                    id.col,
                                )?;
                                self.builder.dup();
                                self.builder.ldfield(field_idx as u32);
                                self.emit_value_copy(&field_ty);
                                let var_id = self
                                    .local_scope
                                    .as_mut()
                                    .unwrap()
                                    .add_variable(id.name.clone(), field_ty, is_mutable)
                                    .map_err(|_| SemanticError::VariableOutsideFunction {
                                        name: id.name.to_string(),
                                        pos: id.pos(),
                                    })?;
                                self.builder.initvar(var_id);
                            }
                        }

                        self.builder.pop();
                        Ok(Type::Primitive(PrimitiveType::Unit))
                    }
                    Type::Enum(enum_type_id) => {
                        let enum_def = match self.symbol_table.get_type(enum_type_id) {
                            TypeDefinition::Enum(e) => e.clone(),
                            _ => {
                                return Err(SemanticError::Other(
                                    "Expected enum type definition".to_string(),
                                ));
                            }
                        };

                        let variant_opt = enum_def
                            .variants
                            .iter()
                            .enumerate()
                            .find(|(_, (name, _))| name == &variant_name.name);

                        let (_variant_index, field_types) =
                            if let Some((idx, (_, types))) = variant_opt {
                                (idx, types.clone())
                            } else {
                                return Err(SemanticError::TypeMismatch {
                                    lhs: format!("Enum '{}'", enum_def.qualified_name),
                                    rhs: format!("Unknown variant '{}'", variant_name.name),
                                    pos: variant_name.pos(),
                                });
                            };

                        if sub_patterns.len() != field_types.len() {
                            return Err(SemanticError::TypeMismatch {
                                lhs: format!(
                                    "{} fields in variant '{}'",
                                    field_types.len(),
                                    variant_name.name
                                ),
                                rhs: format!("{} patterns provided", sub_patterns.len()),
                                pos: variant_name.pos(),
                            });
                        }

                        // Generate RHS expression
                        self.generate_destructure_source(expression)?;

                        // Extract and bind each payload field
                        for (field_idx, sub_pat) in sub_patterns.iter().enumerate() {
                            if !sub_pat.is_wildcard()
                                && let Pattern::Identifier(id) = sub_pat
                            {
                                self.builder.dup();
                                self.builder.ldfield((field_idx + 1) as u32);
                                let field_ty = field_types[field_idx].clone();
                                self.emit_value_copy(&field_ty);
                                let var_id = self
                                    .local_scope
                                    .as_mut()
                                    .unwrap()
                                    .add_variable(id.name.clone(), field_ty, is_mutable)
                                    .map_err(|_| SemanticError::VariableOutsideFunction {
                                        name: id.name.to_string(),
                                        pos: id.pos(),
                                    })?;
                                self.builder.initvar(var_id);
                            }
                        }

                        // Pop the enum value from the stack
                        self.builder.pop();

                        Ok(Type::Primitive(PrimitiveType::Unit))
                    }
                    _ => Err(SemanticError::TypeMismatch {
                        lhs: "Enum or Struct type".to_string(),
                        rhs: format!(
                            "'{}.{}' is neither an enum nor a struct",
                            enum_name.name, variant_name.name
                        ),
                        pos: enum_name.pos(),
                    }),
                }
            }

            Pattern::TuplePattern { sub_patterns } => {
                // Generate RHS expression (should be a tuple)
                let rhs_type = self.generate_destructure_source(expression)?;

                let element_types = match &rhs_type {
                    Type::Tuple(types) => types.clone(),
                    _ => {
                        return Err(SemanticError::Other(format!(
                            "Cannot destructure non-tuple type '{}' with tuple pattern",
                            rhs_type.to_string()
                        )));
                    }
                };

                if sub_patterns.len() != element_types.len() {
                    return Err(SemanticError::Other(format!(
                        "Tuple destructure: expected {} elements, found {} patterns",
                        element_types.len(),
                        sub_patterns.len()
                    )));
                }

                let tuple_index_id = self.add_string_constant("tuple.index");

                for (idx, sub_pat) in sub_patterns.iter().enumerate() {
                    if !sub_pat.is_wildcard()
                        && let Pattern::Identifier(id) = sub_pat
                    {
                        self.builder.dup();
                        self.builder.ldi(idx as i64);
                        self.builder.call_host_function(tuple_index_id);
                        let elem_ty = element_types[idx].clone();
                        self.emit_value_copy(&elem_ty);
                        let var_id = self
                            .local_scope
                            .as_mut()
                            .unwrap()
                            .add_variable(id.name.clone(), elem_ty, is_mutable)
                            .map_err(|_| SemanticError::VariableOutsideFunction {
                                name: id.name.to_string(),
                                pos: id.pos(),
                            })?;
                        self.builder.initvar(var_id);
                    }
                }

                // Pop the tuple value from the stack
                self.builder.pop();

                Ok(Type::Primitive(PrimitiveType::Unit))
            }

            _ => Err(SemanticError::Other(
                "Unsupported pattern in let destructuring".to_string(),
            )),
        }
    }

    fn generate_function_decl(&mut self, declaration: FunctionDeclaration) -> SaResult<Type> {
        self.process_function_declaration(declaration)?;
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    fn generate_throw(&mut self, expression: Expression) -> SaResult<Type> {
        self.generate_expression(expression)?;
        self.builder.throw();
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    pub(super) fn generate_enum_decl(
        &mut self,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        values: Vec<EnumVariant>,
        methods: Vec<StructMethod>,
    ) -> SaResult<Type> {
        let type_id = self.register_enum_decl(
            is_pub,
            name.clone(),
            attributes.clone(),
            conformance.clone(),
            type_parameters.clone(),
        )?;
        self.resolve_enum_decl(
            type_id,
            is_pub,
            name,
            attributes,
            conformance,
            type_parameters,
            values,
            methods,
        )?;
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    pub(super) fn register_enum_decl(
        &mut self,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        _conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
    ) -> SaResult<TypeId> {
        let qualified_name = self.symbol_table.get_new_symbol_qualified_name(&name.name);

        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();

        let type_param_bounds_list: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        let ty = Enum {
            qualified_name: qualified_name.clone(),
            is_pub,
            variants: Vec::new(),
            attributes: attributes.clone(),
            type_parameters: type_param_names,
            type_param_bounds: type_param_bounds_list,
            generic_variant_types: if type_parameters.is_empty() {
                None
            } else {
                Some(Vec::new())
            },
            monomorphization: None,
            conforming_to: Vec::new(),
            conforming_to_args: Vec::new(),
            methods: Vec::new(),
            source_module: None,
        };
        let type_id = self.symbol_table.add_type(TypeDefinition::Enum(ty));

        let symbol = Symbol::new(
            name.name.clone(),
            qualified_name.clone(),
            SymbolKind::Type(type_id),
        );
        self.symbol_table.push_symbol(symbol);
        self.symbol_table.pop_symbol();

        let _ = is_pub;
        Ok(type_id)
    }

    pub(super) fn resolve_enum_decl(
        &mut self,
        type_id: TypeId,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        values: Vec<EnumVariant>,
        methods: Vec<StructMethod>,
    ) -> SaResult<Type> {
        self.resolve_enum_shape(
            type_id,
            is_pub,
            &name,
            &attributes,
            &conformance,
            &type_parameters,
            values,
        )?;
        self.register_enum_methods(type_id, &type_parameters, &methods)?;
        self.generate_enum_method_bodies_and_check_conformance(
            type_id,
            &name,
            &type_parameters,
            methods,
        )?;
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    /// Pass 1b-shape: resolve enum variants, conformance list, and write
    /// the type definition to the symbol table. No method registration or
    /// body generation. Required as the first sub-pass before any method
    /// signature registration so that variant payloads referencing later
    /// types resolve correctly.
    pub(super) fn resolve_enum_shape(
        &mut self,
        type_id: TypeId,
        is_pub: bool,
        name: &Identifier,
        attributes: &[Attribute],
        conformance: &[crate::ast::Type],
        type_parameters: &[TypeParameter],
        values: Vec<EnumVariant>,
    ) -> SaResult<()> {
        Self::validate_no_intrinsic_or_foreign_attr(attributes, "enum")?;

        let symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| {
                SemanticError::Other(format!("Type symbol not found for enum '{}'", name.name))
            })?;
        self.symbol_table.push_existing_symbol(symbol_id);

        let qualified_name = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Enum(e) => e.qualified_name.clone(),
            _ => {
                self.symbol_table.pop_symbol();
                return Err(SemanticError::Other(format!(
                    "Type id {} is not an enum",
                    type_id
                )));
            }
        };
        let is_generic = !type_parameters.is_empty();

        let (variants, generic_variant_types) = if is_generic {
            let generic_types: Vec<Vec<crate::ast::Type>> =
                values.iter().map(|v| v.fields.clone()).collect();
            let variants: Vec<(InternedString, Vec<Type>)> =
                values.iter().map(|v| (v.name.clone(), vec![])).collect();
            (variants, Some(generic_types))
        } else {
            let mut resolved_variants = Vec::new();
            for variant in values {
                let mut field_types = Vec::new();
                for field_type in &variant.fields {
                    let resolved_type = self.get_semantic_type(field_type)?;
                    if self.type_contains_ref(&resolved_type) {
                        return Err(SemanticError::Other(format!(
                            "Enum variant '{}' cannot contain non-escapable ref<T> payload type '{}'",
                            variant.name,
                            self.type_to_string(&resolved_type)
                        )));
                    }
                    field_types.push(resolved_type);
                }
                resolved_variants.push((variant.name.clone(), field_types));
            }
            (resolved_variants, None)
        };

        let (conforming_to, conforming_to_args) = self.resolve_conformances(conformance)?;

        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();

        let type_param_bounds_list: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        let ty = Enum {
            qualified_name,
            is_pub,
            variants,
            attributes: attributes.to_vec(),
            type_parameters: type_param_names,
            type_param_bounds: type_param_bounds_list,
            generic_variant_types,
            monomorphization: None,
            conforming_to_args,
            conforming_to,
            methods: Vec::new(),
            source_module: None,
        };
        self.symbol_table
            .update_type(type_id, TypeDefinition::Enum(ty));

        self.symbol_table.pop_symbol();
        Ok(())
    }

    /// Pass 1b-method-sigs: register every enum method's signature so that
    /// method-body generation in any same-module type can resolve qualified
    /// calls regardless of declaration order. Must run after every type's
    /// shape has been resolved.
    pub(super) fn register_enum_methods(
        &mut self,
        type_id: TypeId,
        type_parameters: &[TypeParameter],
        methods: &[StructMethod],
    ) -> SaResult<()> {
        self.with_type_method_scope(type_id, type_parameters, |this| {
            let mut names = std::collections::HashSet::new();
            for method in methods {
                if !names.insert(method.function.name.name.clone()) {
                    return Err(SemanticError::Other(format!(
                        "Duplicate enum member '{}' at line {} column {}",
                        method.function.name.name,
                        method.function.name.line,
                        method.function.name.col
                    )));
                }
                this.register_function_signature(&method.function)?;
            }
            Ok(())
        })
    }

    /// Pass 1b-method-bodies: generate each enum method body and then run
    /// the conformance check (which only requires registered signatures,
    /// not bodies).
    pub(super) fn generate_enum_method_bodies_and_check_conformance(
        &mut self,
        type_id: TypeId,
        name: &Identifier,
        type_parameters: &[TypeParameter],
        methods: Vec<StructMethod>,
    ) -> SaResult<()> {
        self.with_type_method_scope(type_id, type_parameters, |this| {
            for method in methods {
                this.generate_function_body(method.function)?;
            }
            Ok(())
        })?;
        let (conforming_to, conforming_to_args) = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Enum(e) if e.type_parameters.is_empty() => {
                (e.conforming_to.clone(), e.conforming_to_args.clone())
            }
            _ => (Vec::new(), Vec::new()),
        };
        let symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| {
                SemanticError::Other(format!("Type symbol not found for enum '{}'", name.name))
            })?;
        self.symbol_table.push_existing_symbol(symbol_id);
        let result = self.check_struct_conformance(
            type_id,
            &conforming_to,
            &conforming_to_args,
            name.line,
            name.col,
        );
        self.symbol_table.pop_symbol();
        result
    }

    pub(super) fn generate_struct_decl(
        &mut self,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        fields: Vec<StructField>,
        methods: Vec<StructMethod>,
    ) -> SaResult<Type> {
        let type_id = self.register_struct_decl(
            is_pub,
            name.clone(),
            attributes.clone(),
            conformance.clone(),
            type_parameters.clone(),
        )?;
        self.resolve_struct_decl(
            type_id,
            is_pub,
            name,
            attributes,
            conformance,
            type_parameters,
            fields,
            methods,
        )?;
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    pub(super) fn register_struct_decl(
        &mut self,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        _conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
    ) -> SaResult<TypeId> {
        let qualified_name = self.symbol_table.get_new_symbol_qualified_name(&name.name);

        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();

        let type_param_bounds_list: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        let ty = Struct {
            qualified_name: qualified_name.clone(),
            is_pub,
            fields: Vec::new(),
            field_visibility: Vec::new(),
            field_defaults: Vec::new(),
            field_default_thunks: Vec::new(),
            attributes: attributes.clone(),
            type_parameters: type_param_names,
            type_param_bounds: type_param_bounds_list,
            generic_field_types: if type_parameters.is_empty() {
                None
            } else {
                Some(Vec::new())
            },
            monomorphization: None,
            conforming_to: Vec::new(),
            conforming_to_args: Vec::new(),
            methods: Vec::new(),
            source_module: None,
        };
        let type_id = self.symbol_table.add_type(TypeDefinition::Struct(ty));

        let symbol = Symbol::new(
            name.name.clone(),
            qualified_name.clone(),
            SymbolKind::Type(type_id),
        );
        self.symbol_table.push_symbol(symbol);
        self.symbol_table.pop_symbol();

        let _ = is_pub;
        Ok(type_id)
    }

    pub(super) fn resolve_struct_decl(
        &mut self,
        type_id: TypeId,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        conformance: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        fields: Vec<StructField>,
        methods: Vec<StructMethod>,
    ) -> SaResult<Type> {
        self.resolve_struct_shape(
            type_id,
            is_pub,
            &name,
            &attributes,
            &conformance,
            &type_parameters,
            &fields,
        )?;
        self.register_struct_methods(type_id, &type_parameters, &methods)?;
        self.generate_struct_method_bodies_and_check_conformance(
            type_id,
            &name,
            &type_parameters,
            methods,
        )?;
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    /// Pass 1b-shape: resolve struct fields and conformance, then write the
    /// final type definition (with empty `methods`) to the symbol table.
    /// Method registration and body generation are split off so that all
    /// same-module types reach this point before any of their method
    /// bodies are lowered.
    pub(super) fn resolve_struct_shape(
        &mut self,
        type_id: TypeId,
        is_pub: bool,
        name: &Identifier,
        attributes: &[Attribute],
        conformance: &[crate::ast::Type],
        type_parameters: &[TypeParameter],
        fields: &[StructField],
    ) -> SaResult<()> {
        Self::validate_no_intrinsic_or_foreign_attr(attributes, "struct")?;

        let symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| {
                SemanticError::Other(format!("Type symbol not found for struct '{}'", name.name))
            })?;
        self.symbol_table.push_existing_symbol(symbol_id);

        let qualified_name = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Struct(s) => s.qualified_name.clone(),
            _ => {
                self.symbol_table.pop_symbol();
                return Err(SemanticError::Other(format!(
                    "Type id {} is not a struct",
                    type_id
                )));
            }
        };

        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();

        let type_param_bounds_list: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        let is_generic = !type_param_names.is_empty();
        let field_visibility: Vec<bool> = fields.iter().map(|f| f.is_pub).collect();

        let (fields_with_types, generic_field_types) = if is_generic {
            let parsed_field_types: Vec<crate::ast::Type> =
                fields.iter().map(|f| f.field_type.clone()).collect();

            let placeholder_fields: Vec<(InternedString, Type)> = fields
                .iter()
                .enumerate()
                .map(|(idx, f)| {
                    let field_name = f
                        .name
                        .as_ref()
                        .map(|n| n.name.clone())
                        .unwrap_or_else(|| InternedString::from(idx.to_string()));
                    (field_name, Type::Primitive(PrimitiveType::Unit))
                })
                .collect();

            (placeholder_fields, Some(parsed_field_types))
        } else {
            let mut resolved_fields = Vec::new();
            for (idx, f) in fields.iter().enumerate() {
                let field_type = self.get_semantic_type(&f.field_type)?;
                if self.type_contains_ref(&field_type) {
                    let field_name = f
                        .name
                        .as_ref()
                        .map(|n| n.name.to_string())
                        .unwrap_or_else(|| idx.to_string());
                    return Err(SemanticError::Other(format!(
                        "Struct field '{}' cannot contain non-escapable ref<T> type '{}'",
                        field_name,
                        self.type_to_string(&field_type)
                    )));
                }
                let field_name = f
                    .name
                    .as_ref()
                    .map(|n| n.name.clone())
                    .unwrap_or_else(|| InternedString::from(idx.to_string()));
                resolved_fields.push((field_name, field_type));
            }
            (resolved_fields, None)
        };

        let field_defaults = fields.iter().map(|f| f.default_value.clone()).collect();
        let (conforming_to, conforming_to_args) = self.resolve_conformances(conformance)?;

        let ty = Struct {
            qualified_name,
            is_pub,
            fields: fields_with_types,
            field_visibility,
            field_defaults,
            field_default_thunks: Vec::new(),
            attributes: attributes.to_vec(),
            type_parameters: type_param_names,
            type_param_bounds: type_param_bounds_list,
            generic_field_types,
            monomorphization: None,
            conforming_to_args,
            conforming_to,
            methods: Vec::new(),
            source_module: None,
        };
        let is_generic_struct = ty.generic_field_types.is_some();
        self.symbol_table
            .update_type(type_id, TypeDefinition::Struct(ty));

        // Generic structs resolve their field types only at monomorphization,
        // which reserves the thunks for the substituted shape instead.
        if !is_generic_struct {
            self.reserve_field_default_thunks(type_id, fields)?;
        }

        self.symbol_table.pop_symbol();
        Ok(())
    }

    /// Reserve a default-value thunk for every field that declares one.
    /// The thunk bodies are compiled in pass 1c (see `defaults.rs`).
    pub(super) fn reserve_field_default_thunks(
        &mut self,
        type_id: TypeId,
        fields: &[StructField],
    ) -> SaResult<()> {
        let field_types: Vec<Type> = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Struct(s) => s.fields.iter().map(|(_, ty)| ty.clone()).collect(),
            _ => return Ok(()),
        };

        for (idx, f) in fields.iter().enumerate() {
            let Some(default_expr) = &f.default_value else {
                continue;
            };
            let Some(expected_type) = field_types.get(idx).cloned() else {
                continue;
            };
            let field_name = f
                .name
                .as_ref()
                .map(|n| n.name.to_string())
                .unwrap_or_else(|| idx.to_string());
            let pos = f
                .name
                .as_ref()
                .and_then(|n| crate::errors::SourcePos::at(n.line, n.col));

            self.reserve_default_thunk(
                super::defaults::DefaultOwner::StructField(type_id),
                idx,
                default_expr.clone(),
                expected_type,
                format!("field '{}'", field_name),
                pos,
            )?;
        }

        Ok(())
    }

    /// Pass 1b-method-sigs: register every struct method's signature.
    pub(super) fn register_struct_methods(
        &mut self,
        type_id: TypeId,
        type_parameters: &[TypeParameter],
        methods: &[StructMethod],
    ) -> SaResult<()> {
        self.with_type_method_scope(type_id, type_parameters, |this| {
            let mut names = std::collections::HashSet::new();
            for method in methods {
                if !names.insert(method.function.name.name.clone()) {
                    return Err(SemanticError::Other(format!(
                        "Duplicate struct member '{}' at line {} column {}",
                        method.function.name.name,
                        method.function.name.line,
                        method.function.name.col
                    )));
                }
                this.register_function_signature(&method.function)?;
            }
            Ok(())
        })
    }

    /// Pass 1b-method-bodies: generate each struct method body, then run
    /// the conformance check (which only consults signatures via
    /// `find_type_method`, not bodies).
    pub(super) fn generate_struct_method_bodies_and_check_conformance(
        &mut self,
        type_id: TypeId,
        name: &Identifier,
        type_parameters: &[TypeParameter],
        methods: Vec<StructMethod>,
    ) -> SaResult<()> {
        self.with_type_method_scope(type_id, type_parameters, |this| {
            for method in methods {
                this.generate_function_body(method.function)?;
            }
            Ok(())
        })?;
        // A generic type's method signatures are placeholders until it is
        // instantiated, so conformance is checked at each monomorphization
        // instead (`monomorph.rs::materialize_conformance`).
        let (conforming_to, conforming_to_args) = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Struct(s) if s.type_parameters.is_empty() => {
                (s.conforming_to.clone(), s.conforming_to_args.clone())
            }
            _ => (Vec::new(), Vec::new()),
        };
        let symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| {
                SemanticError::Other(format!("Type symbol not found for struct '{}'", name.name))
            })?;
        self.symbol_table.push_existing_symbol(symbol_id);
        let result = self.check_struct_conformance(
            type_id,
            &conforming_to,
            &conforming_to_args,
            name.line,
            name.col,
        );
        self.symbol_table.pop_symbol();
        result
    }

    /// Push the type's symbol onto the chain and swap enclosing type
    /// parameters for the duration of `f`, then restore. Shared helper
    /// for the method-sig and method-body sub-passes.
    fn with_type_method_scope<R>(
        &mut self,
        type_id: TypeId,
        type_parameters: &[TypeParameter],
        f: impl FnOnce(&mut Self) -> SaResult<R>,
    ) -> SaResult<R> {
        let symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| {
                SemanticError::Other(format!("Type symbol not found for type id {}", type_id))
            })?;
        self.symbol_table.push_existing_symbol(symbol_id);

        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();
        let type_param_bounds_list: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        let prev_p = std::mem::replace(&mut self.enclosing_type_params, type_param_names);
        let prev_b = std::mem::replace(
            &mut self.enclosing_type_param_bounds,
            type_param_bounds_list,
        );

        let result = f(self);

        self.enclosing_type_params = prev_p;
        self.enclosing_type_param_bounds = prev_b;
        self.symbol_table.pop_symbol();

        result
    }

    pub(super) fn generate_proto_decl(
        &mut self,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        bases: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        methods: Vec<ProtoMethod>,
    ) -> SaResult<Type> {
        let type_id = self.register_proto_decl(
            is_pub,
            name.clone(),
            attributes.clone(),
            type_parameters.clone(),
        )?;
        self.resolve_proto_decl(
            type_id,
            is_pub,
            name.clone(),
            attributes,
            bases,
            type_parameters,
            methods,
        )?;
        self.finalize_proto_declarations(&[(type_id, name)])?;
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    pub(super) fn register_proto_decl(
        &mut self,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        type_parameters: Vec<TypeParameter>,
    ) -> SaResult<TypeId> {
        let qualified_name = self.symbol_table.get_new_symbol_qualified_name(&name.name);
        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();
        let type_param_bounds: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();
        let ty = Proto {
            qualified_name: qualified_name.clone(),
            is_pub,
            bases: vec![],
            methods: vec![],
            type_parameters: type_param_names,
            type_param_bounds,
            method_templates: vec![],
            attributes: attributes.clone(),
            foreign_type_tag: None,
            foreign_uuid: None,
            foreign_finalizer: None,
        };
        let type_id = self.symbol_table.add_type(TypeDefinition::Proto(ty));

        let symbol = Symbol::new(
            name.name.clone(),
            qualified_name.clone(),
            SymbolKind::Type(type_id),
        );
        self.symbol_table.push_symbol(symbol);
        self.symbol_table.pop_symbol();

        let _ = is_pub;
        Ok(type_id)
    }

    pub(super) fn resolve_proto_decl(
        &mut self,
        type_id: TypeId,
        is_pub: bool,
        name: Identifier,
        attributes: Vec<Attribute>,
        bases: Vec<crate::ast::Type>,
        type_parameters: Vec<TypeParameter>,
        methods: Vec<ProtoMethod>,
    ) -> SaResult<Type> {
        Self::validate_proto_attrs(&attributes)?;

        let symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| {
                SemanticError::Other(format!("Type symbol not found for proto '{}'", name.name))
            })?;
        self.symbol_table.push_existing_symbol(symbol_id);

        let qualified_name = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Proto(p) => p.qualified_name.clone(),
            _ => {
                self.symbol_table.pop_symbol();
                return Err(SemanticError::Other(format!(
                    "Type id {} is not a proto",
                    type_id
                )));
            }
        };

        // Always preserve method shapes as parsed-AST templates so that
        // generic protos can substitute their type parameters per use-site.
        let method_templates: Vec<(
            InternedString,
            Vec<crate::ast::Type>,
            Option<crate::ast::Type>,
        )> = methods
            .iter()
            .map(|m| {
                (
                    m.name.name.clone(),
                    m.parameters.iter().map(|p| p.arg_type.clone()).collect(),
                    m.return_type.clone(),
                )
            })
            .collect();

        let type_param_names: Vec<InternedString> = type_parameters
            .iter()
            .map(|tp| tp.name.name.clone())
            .collect();
        let type_param_bounds: Vec<Vec<InternedString>> = type_parameters
            .iter()
            .map(|tp| tp.bounds.iter().map(|b| b.name.clone()).collect())
            .collect();

        // Eagerly resolve method signatures only when this is a non-generic
        // proto. Generic protos populate `methods` lazily at each use-site by
        // substituting `method_templates` (see `check_struct_conformance` and
        // `generate_proto_dispatch`). Resolving with `T` in scope here would
        // require a `Type::TypeParameter` form the rest of the type system
        // doesn't carry, so we keep `methods` empty in the generic case.
        let mut methods_with_types: Vec<(InternedString, Vec<Type>, Option<Type>)> = Vec::new();
        for method in &methods {
            if method
                .return_type
                .as_ref()
                .is_some_and(Self::parsed_type_has_view)
            {
                return Err(SemanticError::Other(
                    "Protocol methods cannot return a non-escapable borrowed view".into(),
                ));
            }
        }
        if type_parameters.is_empty() {
            for m in &methods {
                let mut params = Vec::new();
                for p in &m.parameters {
                    params.push(self.get_semantic_type(&p.arg_type)?);
                }
                let return_type = match &m.return_type {
                    Some(t) => Some(self.get_semantic_type(t)?),
                    None => None,
                };
                methods_with_types.push((m.name.name.clone(), params, return_type));
            }
        }

        let foreign_attrs = Self::extract_foreign_attrs(&attributes)?;
        let base_ids = self.resolve_proto_bases(&name, &type_parameters, &bases)?;
        let ty = Proto {
            qualified_name: qualified_name.clone(),
            is_pub,
            bases: base_ids,
            methods: methods_with_types.clone(),
            type_parameters: type_param_names,
            type_param_bounds,
            method_templates,
            attributes: attributes.clone(),
            foreign_type_tag: foreign_attrs.as_ref().and_then(|f| f.type_tag.clone()),
            foreign_uuid: foreign_attrs.as_ref().and_then(|f| f.uuid.clone()),
            foreign_finalizer: foreign_attrs.as_ref().and_then(|f| f.finalizer.clone()),
        };
        self.symbol_table
            .update_type(type_id, TypeDefinition::Proto(ty));

        self.symbol_table.pop_symbol();

        if foreign_attrs.is_some() && !type_parameters.is_empty() {
            return Err(SemanticError::Other(format!(
                "@foreign proto '{}' may not have type parameters",
                qualified_name
            )));
        }

        let _ = is_pub;

        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    fn resolve_proto_bases(
        &mut self,
        proto_name: &Identifier,
        type_parameters: &[TypeParameter],
        bases: &[crate::ast::Type],
    ) -> SaResult<Vec<TypeId>> {
        if !bases.is_empty() && !type_parameters.is_empty() {
            return Err(SemanticError::Other(format!(
                "proto inheritance is currently supported only for non-generic protos; '{}' declares type parameters",
                proto_name.name
            )));
        }

        let mut resolved = Vec::with_capacity(bases.len());
        for base in bases {
            let identifier = match base {
                crate::ast::Type::Identifier(identifier) => identifier,
                crate::ast::Type::Generic { base, .. } => {
                    return Err(SemanticError::Other(format!(
                        "generic proto bases are not supported; '{}' inherits from '{}' at line {} column {}",
                        proto_name.name, base.name, base.line, base.col
                    )));
                }
                other => {
                    return Err(SemanticError::Other(format!(
                        "proto base must be a proto name, found '{}' in declaration of '{}'",
                        other.get_name(),
                        proto_name.name
                    )));
                }
            };
            let base_id = self.resolve_proto_identifier(identifier)?;
            if resolved.contains(&base_id) {
                return Err(SemanticError::Other(format!(
                    "proto '{}' lists duplicate base '{}'",
                    proto_name.name, identifier.name
                )));
            }
            resolved.push(base_id);
        }
        Ok(resolved)
    }

    pub(super) fn finalize_proto_declarations(
        &mut self,
        protos: &[(TypeId, Identifier)],
    ) -> SaResult<()> {
        let mut visiting = std::collections::HashSet::new();
        let mut done = std::collections::HashSet::new();
        let mut stack = Vec::new();
        for &(type_id, _) in protos {
            self.finalize_proto_inheritance(type_id, &mut visiting, &mut done, &mut stack)?;
        }

        for (type_id, name) in protos {
            let proto = match self.symbol_table.get_type(*type_id) {
                TypeDefinition::Proto(proto) => proto.clone(),
                _ => continue,
            };
            let Some(foreign) = Self::extract_foreign_attrs(&proto.attributes)? else {
                continue;
            };
            self.synthesize_foreign_carrier(
                name,
                &proto.qualified_name,
                *type_id,
                foreign,
                &proto.methods,
            )?;
        }
        Ok(())
    }

    fn finalize_proto_inheritance(
        &mut self,
        type_id: TypeId,
        visiting: &mut std::collections::HashSet<TypeId>,
        done: &mut std::collections::HashSet<TypeId>,
        stack: &mut Vec<TypeId>,
    ) -> SaResult<()> {
        if done.contains(&type_id) {
            return Ok(());
        }
        if !visiting.insert(type_id) {
            let start = stack.iter().position(|id| *id == type_id).unwrap_or(0);
            let mut names = stack[start..]
                .iter()
                .map(|id| self.proto_name(*id))
                .collect::<Vec<_>>();
            names.push(self.proto_name(type_id));
            return Err(SemanticError::Other(format!(
                "proto inheritance cycle detected: {}",
                names.join(" -> ")
            )));
        }
        stack.push(type_id);

        let proto = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Proto(proto) => proto.clone(),
            _ => {
                return Err(SemanticError::Other(format!(
                    "type {} in proto inheritance graph is not a proto",
                    type_id
                )));
            }
        };

        if !proto.bases.is_empty() && !proto.type_parameters.is_empty() {
            return Err(SemanticError::Other(format!(
                "proto inheritance is currently supported only for non-generic protos; '{}' is generic",
                proto.qualified_name
            )));
        }

        let derived_is_foreign = proto.foreign_type_tag.is_some();
        let mut flattened = Vec::new();
        let mut origins = std::collections::HashMap::<InternedString, String>::new();

        for base_id in &proto.bases {
            self.finalize_proto_inheritance(*base_id, visiting, done, stack)?;
            let base = match self.symbol_table.get_type(*base_id) {
                TypeDefinition::Proto(base) => base.clone(),
                _ => {
                    return Err(SemanticError::Other(format!(
                        "base of proto '{}' is not a proto",
                        proto.qualified_name
                    )));
                }
            };
            if !base.type_parameters.is_empty() {
                return Err(SemanticError::Other(format!(
                    "proto '{}' cannot inherit from generic proto '{}'",
                    proto.qualified_name, base.qualified_name
                )));
            }
            if derived_is_foreign != base.foreign_type_tag.is_some() {
                return Err(SemanticError::Other(format!(
                    "foreign and non-foreign protos cannot be mixed in inheritance: '{}' -> '{}'",
                    proto.qualified_name, base.qualified_name
                )));
            }
            for method in &base.methods {
                Self::merge_inherited_proto_method(
                    &proto.qualified_name,
                    &base.qualified_name,
                    method,
                    &mut flattened,
                    &mut origins,
                )?;
            }
        }

        for method in &proto.methods {
            Self::merge_inherited_proto_method(
                &proto.qualified_name,
                &proto.qualified_name,
                method,
                &mut flattened,
                &mut origins,
            )?;
        }

        let mut finalized = proto;
        finalized.methods = flattened;
        self.symbol_table
            .update_type(type_id, TypeDefinition::Proto(finalized));

        stack.pop();
        visiting.remove(&type_id);
        done.insert(type_id);
        Ok(())
    }

    fn merge_inherited_proto_method(
        derived_name: &str,
        origin_name: &str,
        method: &(InternedString, Vec<Type>, Option<Type>),
        methods: &mut Vec<(InternedString, Vec<Type>, Option<Type>)>,
        origins: &mut std::collections::HashMap<InternedString, String>,
    ) -> SaResult<()> {
        if let Some(existing) = methods.iter().find(|existing| existing.0 == method.0) {
            if existing.1 == method.1 && existing.2 == method.2 {
                return Ok(());
            }
            let previous = origins
                .get(&method.0)
                .map(String::as_str)
                .unwrap_or("<unknown>");
            return Err(SemanticError::Other(format!(
                "proto '{}' inherits conflicting signatures for method '{}' from '{}' and '{}'",
                derived_name, method.0, previous, origin_name
            )));
        }
        origins.insert(method.0.clone(), origin_name.to_string());
        methods.push(method.clone());
        Ok(())
    }

    fn proto_name(&self, type_id: TypeId) -> String {
        match self.symbol_table.types.get(type_id as usize) {
            Some(TypeDefinition::Proto(proto)) => proto.qualified_name.to_string(),
            _ => format!("type({type_id})"),
        }
    }

    /// Synthesise the hidden `__ForeignCarrier_<F>` struct for an `@foreign`
    /// proto `F`. The carrier:
    ///   - has no fields,
    ///   - conforms to `F`,
    ///   - exposes one child symbol per proto method, with kind
    ///     `SymbolKind::HostMethod`.
    ///
    /// The runtime's `build_vtable` walks `Struct.conforming_to` and reads
    /// child symbols by method name, so the carrier's vtable entries are
    /// populated automatically without any new dispatch code at registration
    /// time.
    fn synthesize_foreign_carrier(
        &mut self,
        proto_ident: &Identifier,
        proto_qualified_name: &InternedString,
        proto_type_id: crate::semantic::TypeId,
        foreign: super::helpers::ForeignAttrs,
        methods: &[(InternedString, Vec<Type>, Option<Type>)],
    ) -> SaResult<()> {
        // Validate required keys.
        let dispatcher = foreign.dispatcher.ok_or_else(|| {
            SemanticError::Other(format!(
                "@foreign proto '{}' is missing required key 'dispatcher' at line {} column {}",
                proto_ident.name, proto_ident.line, proto_ident.col,
            ))
        })?;
        let type_tag = foreign.type_tag.ok_or_else(|| {
            SemanticError::Other(format!(
                "@foreign proto '{}' is missing required key 'type_tag' at line {} column {}",
                proto_ident.name, proto_ident.line, proto_ident.col,
            ))
        })?;

        // Enforce type_tag uniqueness across the module.
        if let Some((prev_line, prev_col)) = self.seen_foreign_type_tags.get(&type_tag).copied() {
            return Err(SemanticError::Other(format!(
                "@foreign type_tag '{}' on proto '{}' at line {} column {} is already claimed by a previous proto at line {} column {}",
                type_tag, proto_ident.name, proto_ident.line, proto_ident.col, prev_line, prev_col,
            )));
        }
        self.seen_foreign_type_tags
            .insert(type_tag.clone(), (proto_ident.line, proto_ident.col));

        // Allocate the carrier struct's qualified name and TypeId. The
        // double-underscore prefix is a soft convention: user code is
        // unlikely to type that identifier.
        let carrier_local_name =
            InternedString::from(format!("__ForeignCarrier_{}", proto_ident.name));
        let carrier_qualified_name = InternedString::from(format!(
            "{}{}",
            // The proto's qualified_name is "<scope>.<protoname>"; replace
            // the trailing proto name with the carrier name so every foreign
            // proto gets a distinct qualified carrier in the same scope.
            proto_qualified_name
                .as_str()
                .strip_suffix(proto_ident.name.as_str())
                .unwrap_or(proto_qualified_name.as_str()),
            carrier_local_name,
        ));

        let carrier_struct = Struct {
            qualified_name: carrier_qualified_name.clone(),
            is_pub: false,
            fields: Vec::new(),
            field_visibility: Vec::new(),
            field_defaults: Vec::new(),
            field_default_thunks: Vec::new(),
            attributes: Vec::new(),
            type_parameters: Vec::new(),
            type_param_bounds: Vec::new(),
            generic_field_types: None,
            monomorphization: None,
            conforming_to: vec![proto_type_id],
            conforming_to_args: vec![Vec::new()],
            methods: Vec::new(),
            source_module: None,
        };
        let carrier_type_id = self
            .symbol_table
            .add_type(TypeDefinition::Struct(carrier_struct));

        // Push the carrier symbol so that subsequent insert_symbol calls
        // attach as its children.
        let carrier_symbol = Symbol::new(
            carrier_local_name.clone(),
            carrier_qualified_name.clone(),
            SymbolKind::Type(carrier_type_id),
        );
        self.symbol_table.push_symbol(carrier_symbol);

        // For each proto method, insert a HostMethod child symbol on the
        // carrier. `build_vtable` will pick these up by name.
        for (idx, (method_name, params, return_type)) in methods.iter().enumerate() {
            let return_kind = match return_type {
                None => crate::semantic::ReturnKind::Void,
                Some(Type::Nullable(_)) => crate::semantic::ReturnKind::Optional,
                Some(_) => crate::semantic::ReturnKind::Value,
            };
            let qualified_method_name =
                InternedString::from(format!("{}.{}", carrier_qualified_name, method_name,));
            let host_method_symbol = Symbol::new(
                method_name.clone(),
                qualified_method_name,
                SymbolKind::HostMethod {
                    dispatcher_name: dispatcher.clone(),
                    method_name: method_name.clone(),
                    type_tag: type_tag.clone(),
                    param_count: params.len() as u32,
                    return_kind,
                    vtable_slot: idx as u32,
                    return_ty: map_host_return_ty(return_type, &self.symbol_table),
                },
            );
            self.symbol_table.insert_symbol(host_method_symbol);
        }

        self.symbol_table.pop_symbol();

        Ok(())
    }

    fn generate_return(
        &mut self,
        expression: Option<Expression>,
        pos: SourcePos,
    ) -> SaResult<Type> {
        let expected =
            self.enclosing_return_types.last().cloned().ok_or_else(|| {
                SemanticError::Other("`return` outside of a function".to_string())
            })?;

        match expression {
            None => {
                if expected != Type::Primitive(PrimitiveType::Unit) {
                    return Err(SemanticError::TypeMismatch {
                        lhs: format!("declared return type {}", self.type_to_string(&expected)),
                        rhs: "no return value (`return;`)".to_string(),
                        pos: Some(pos),
                    });
                }
                self.builder.ldi(0);
            }
            Some(expression) => {
                // Check if this expression involves a move (before consuming it)
                let move_info: Option<(u32, bool)> =
                    if let Expression::Identifier(ref ident) = expression {
                        if let Some(var_id) = self
                            .local_scope
                            .as_ref()
                            .unwrap()
                            .find_variable(&ident.name)
                        {
                            let ty = self.local_scope.as_ref().unwrap().get_variable_type(var_id);
                            if !ty.is_copy_treated(&self.symbol_table) {
                                Some((var_id, false))
                            } else {
                                None
                            }
                        } else if let Some(param_id) =
                            self.local_scope.as_ref().unwrap().find_param(&ident.name)
                        {
                            let ty = self.local_scope.as_ref().unwrap().get_param_type(param_id);
                            if !ty.is_copy_treated(&self.symbol_table) {
                                Some((param_id, true))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                let ty =
                    self.generate_expression_with_expected_type(expression, Some(&expected))?;

                // Mark variable as moved if needed
                if let Some((id, is_param)) = move_info {
                    if is_param {
                        self.mark_param_moved(id);
                    } else {
                        self.mark_variable_moved(id);
                    }
                }

                if self.type_contains_ref(&ty) {
                    return Err(SemanticError::Other(
                        "Cannot return a non-escapable ref value".to_string(),
                    ));
                }

                if expected != ty {
                    return Err(SemanticError::TypeMismatch {
                        lhs: format!("declared return type {}", self.type_to_string(&expected)),
                        rhs: format!("returned value of type {}", self.type_to_string(&ty)),
                        pos: Some(pos),
                    });
                }
            }
        }

        self.builder.ret();
        Ok(Type::Primitive(PrimitiveType::Unit))
    }

    pub(super) fn generate_import(
        &mut self,
        module_path: InternedString,
        alias: Option<InternedString>,
    ) -> SaResult<Type> {
        let resolved_module_path = self.resolve_import_path(&module_path)?;
        // Import semantics: try module first, then symbol from parent module
        let segments: Vec<&str> = resolved_module_path
            .split('.')
            .filter(|s| !s.is_empty())
            .collect();
        if segments.is_empty() {
            return Err(SemanticError::ImportError {
                module_path: module_path.to_string(),
                pos: SourcePos {
                    line: 0,
                    col: 0,
                    module: Some(self._current_module_path.to_string()),
                },
            });
        }

        // Binding name: alias or last segment
        let binding_name: InternedString = alias
            .clone()
            .unwrap_or_else(|| InternedString::from(segments.last().unwrap().to_string()));

        // 1) Try module import: load full module_path
        if let Some(source) = self
            .module_provider
            .load_module_from(&self._current_module_path, &resolved_module_path)
        {
            if !self
                .imported_modules
                .contains_key(resolved_module_path.as_str())
            {
                let imported_module = self.compile_module(&resolved_module_path, source)?;
                self.imported_modules
                    .insert(resolved_module_path.clone(), imported_module);
            }

            let module_id = self
                .symbol_table
                .register_module(resolved_module_path.clone(), 0);
            let module_symbol = Symbol::new(
                binding_name.clone(),
                resolved_module_path.clone(),
                SymbolKind::Module(module_id),
            );
            self.symbol_table.insert_symbol(module_symbol);
            return Ok(Type::Primitive(PrimitiveType::Unit));
        }

        // 2) Fallback: treat last segment as symbol name in parent module
        if segments.len() < 2 {
            return Err(SemanticError::ImportError {
                module_path: module_path.to_string(),
                pos: SourcePos {
                    line: 0,
                    col: 0,
                    module: Some(self._current_module_path.to_string()),
                },
            });
        }

        let parent_path = segments[..segments.len() - 1].join(".");
        let symbol_name = segments.last().unwrap().to_string();

        let parent_source = self
            .module_provider
            .load_module_from(&self._current_module_path, &parent_path)
            .ok_or_else(|| SemanticError::ImportError {
                module_path: parent_path.clone(),
                pos: SourcePos {
                    line: 0,
                    col: 0,
                    module: Some(self._current_module_path.to_string()),
                },
            })?;

        if !self.imported_modules.contains_key(parent_path.as_str()) {
            let imported_module = self.compile_module(&parent_path, parent_source)?;
            self.imported_modules
                .insert(InternedString::from(parent_path.clone()), imported_module);
        }

        let imported_parent = self
            .imported_modules
            .get(parent_path.as_str())
            .cloned()
            .ok_or_else(|| {
                SemanticError::Other(format!("Invalid module import: {}", parent_path))
            })?;
        // Symbols exported from parent: children of root
        let root = imported_parent
            .symbols
            .first()
            .ok_or_else(|| SemanticError::Other(format!("Invalid module root: {}", parent_path)))?;
        if let Some(sym_id) = root.children.get(symbol_name.as_str())
            && let Some(sym) = imported_parent.symbols.get(*sym_id as usize)
        {
            if !self.imported_symbol_is_public(&imported_parent, sym) {
                return Err(SemanticError::Other(format!(
                    "Symbol '{}' in module '{}' is private",
                    symbol_name, parent_path
                )));
            }

            let resolved_kind = match sym.kind {
                SymbolKind::Type(imported_type_id) => {
                    if let Some(existing_symbol) = self
                        .symbol_table
                        .find_symbol_by_qualified_name(&sym.qualified_name)
                    {
                        if let SymbolKind::Type(existing_type_id) = existing_symbol.kind {
                            SymbolKind::Type(existing_type_id)
                        } else {
                            sym.kind.clone()
                        }
                    } else {
                        let mut type_map = std::collections::HashMap::new();
                        let new_type_id = self.import_type_from_module(
                            &imported_parent,
                            imported_type_id,
                            &mut type_map,
                        )?;
                        SymbolKind::Type(new_type_id)
                    }
                }
                _ => sym.kind.clone(),
            };

            let new_symbol = Symbol::new(
                binding_name.clone(),
                sym.qualified_name.clone(),
                resolved_kind,
            );
            self.symbol_table.insert_symbol(new_symbol);
            return Ok(Type::Primitive(PrimitiveType::Unit));
        }

        Err(SemanticError::Other(format!(
            "Symbol '{}' not found in module '{}'",
            symbol_name, parent_path
        )))
    }

    fn resolve_import_path(&self, requested: &str) -> SaResult<InternedString> {
        if let Some(relative) = requested.strip_prefix('.') {
            if relative.is_empty() {
                return Err(SemanticError::Other(
                    "Relative import must name a module".to_string(),
                ));
            }
            if self._current_module_path.as_str() == "$root" {
                return Ok(InternedString::from(relative));
            }
            let parent = if self
                .module_provider
                .module_is_directory(&self._current_module_path)
            {
                self._current_module_path.as_str()
            } else {
                self._current_module_path
                    .as_str()
                    .rsplit_once('.')
                    .map(|(parent, _)| parent)
                    .unwrap_or(self._current_module_path.as_str())
            };
            return Ok(InternedString::from(format!("{parent}.{relative}")));
        }

        if let Some(package_relative) = requested.strip_prefix("_.") {
            if package_relative.is_empty() {
                return Err(SemanticError::Other(
                    "Package-root import must name a module".to_string(),
                ));
            }
            if self._current_module_path.as_str() == "$root" {
                return Ok(InternedString::from(package_relative));
            }
            let package_name =
                self._current_module_path.split('.').next().ok_or_else(|| {
                    SemanticError::Other("Invalid current module path".to_string())
                })?;
            return Ok(InternedString::from(format!(
                "{package_name}.{package_relative}"
            )));
        }

        Ok(InternedString::from(requested))
    }

    /// Helper to resolve protocol conformances from identifiers
    /// Resolve a conformance list (parsed-AST `Type`s like `Iterator<int>`
    /// or bare `Eq`) into the parallel `(proto TypeId, type args)` shape
    /// stored on `Struct`/`Enum`. Each entry's type args are validated
    /// against the proto's declared `type_parameters` arity (the proto must
    /// already be resolved by Pass 1b-shape when this runs).
    fn resolve_conformances(
        &mut self,
        conformance: &[crate::ast::Type],
    ) -> SaResult<(Vec<u32>, Vec<Vec<Type>>)> {
        let mut conforming_to = Vec::with_capacity(conformance.len());
        let mut conforming_to_args = Vec::with_capacity(conformance.len());
        for entry in conformance {
            let (base_ident, parsed_args): (Identifier, &[crate::ast::Type]) = match entry {
                crate::ast::Type::Identifier(id) => (id.clone(), &[]),
                crate::ast::Type::Generic { base, type_args } => {
                    (base.clone(), type_args.as_slice())
                }
                other => {
                    return Err(SemanticError::Other(format!(
                        "conformance entry must be a proto name (got '{}')",
                        other.get_name()
                    )));
                }
            };
            let proto_type_id = self.resolve_proto_identifier(&base_ident)?;
            let expected = match self.symbol_table.types.get(proto_type_id as usize) {
                Some(TypeDefinition::Proto(p)) => p.type_parameters.len(),
                _ => 0,
            };
            if expected != parsed_args.len() {
                return Err(SemanticError::Other(format!(
                    "proto '{}' expects {} type argument(s), found {} at line {} column {}",
                    base_ident.name,
                    expected,
                    parsed_args.len(),
                    base_ident.line,
                    base_ident.col
                )));
            }
            let mut args = Vec::with_capacity(parsed_args.len());
            for a in parsed_args {
                args.push(self.get_semantic_type(a)?);
            }
            conforming_to.push(proto_type_id);
            conforming_to_args.push(args);
        }
        Ok((conforming_to, conforming_to_args))
    }

    pub(super) fn import_type_from_module(
        &mut self,
        module: &Module,
        type_id: u32,
        type_map: &mut std::collections::HashMap<u32, u32>,
    ) -> SaResult<u32> {
        if let Some(&mapped_id) = type_map.get(&type_id) {
            return Ok(mapped_id);
        }

        // Derive source module path from the module's root symbol
        let source_module_path = module
            .symbols
            .first()
            .map(|root| root.qualified_name.clone());

        let type_def = module.types.get(type_id as usize).ok_or_else(|| {
            SemanticError::Other(format!("Type id {} not found in imported module", type_id))
        })?;

        // Check if a type with the same qualified_name already exists in the
        // current symbol table.  This ensures that multiple imports of the same
        // type (e.g. via a return type mapping and a qualified type annotation)
        // share a single TypeId.
        let qualified_name = match type_def {
            TypeDefinition::Struct(s) => &s.qualified_name,
            TypeDefinition::Enum(e) => &e.qualified_name,
            TypeDefinition::Proto(p) => &p.qualified_name,
        };
        if let Some(existing_symbol) = self
            .symbol_table
            .find_symbol_by_qualified_name(qualified_name)
            && let SymbolKind::Type(existing_type_id) = existing_symbol.kind
        {
            type_map.insert(type_id, existing_type_id);
            return Ok(existing_type_id);
        }

        // Reserve a TypeId in the importer's table up-front with a stub
        // definition, then record it in `type_map` *before* recursing on
        // member types. This is essential for self-referential types — e.g.
        // a proto whose methods take `self: ref<F>` would otherwise recurse
        // infinitely back into `import_type_from_module` for the same
        // `type_id` because the second `type_map.get` lookup wouldn't see
        // it yet.
        let qualified_name_owned = qualified_name.clone();
        let stub_def: TypeDefinition = match type_def {
            TypeDefinition::Struct(s) => TypeDefinition::Struct(Struct {
                qualified_name: s.qualified_name.clone(),
                is_pub: s.is_pub,
                fields: Vec::new(),
                field_visibility: s.field_visibility.clone(),
                field_defaults: Vec::new(),
                field_default_thunks: Vec::new(),
                attributes: s.attributes.clone(),
                type_parameters: s.type_parameters.clone(),
                type_param_bounds: s.type_param_bounds.clone(),
                generic_field_types: None,
                monomorphization: None,
                conforming_to: Vec::new(),
                conforming_to_args: Vec::new(),
                methods: Vec::new(),
                source_module: source_module_path.clone(),
            }),
            TypeDefinition::Enum(e) => TypeDefinition::Enum(Enum {
                qualified_name: e.qualified_name.clone(),
                is_pub: e.is_pub,
                variants: Vec::new(),
                attributes: e.attributes.clone(),
                type_parameters: e.type_parameters.clone(),
                type_param_bounds: e.type_param_bounds.clone(),
                generic_variant_types: None,
                monomorphization: None,
                conforming_to: Vec::new(),
                conforming_to_args: Vec::new(),
                methods: Vec::new(),
                source_module: source_module_path.clone(),
            }),
            TypeDefinition::Proto(p) => TypeDefinition::Proto(Proto {
                qualified_name: p.qualified_name.clone(),
                is_pub: p.is_pub,
                bases: Vec::new(),
                methods: Vec::new(),
                type_parameters: p.type_parameters.clone(),
                type_param_bounds: p.type_param_bounds.clone(),
                method_templates: Vec::new(),
                attributes: p.attributes.clone(),
                foreign_type_tag: p.foreign_type_tag.clone(),
                foreign_uuid: p.foreign_uuid.clone(),
                foreign_finalizer: p.foreign_finalizer.clone(),
            }),
        };
        let new_id = self.symbol_table.add_type(stub_def);
        type_map.insert(type_id, new_id);
        // Insert a symbol so find_symbol_by_qualified_name can locate this
        // type during monomorphization (type_to_parsed_type emits the
        // qualified name) and so that recursive imports through the
        // qualified-name lookup find this entry.
        let new_symbol = crate::semantic::Symbol::new(
            qualified_name_owned.clone(),
            qualified_name_owned.clone(),
            SymbolKind::Type(new_id),
        );
        self.symbol_table.insert_symbol(new_symbol);

        // Re-fetch the source type def: the recursive calls below borrow
        // `self` mutably and we can't keep a reference to `module.types`.
        let type_def = module.types.get(type_id as usize).ok_or_else(|| {
            SemanticError::Other(format!("Type id {} not found in imported module", type_id))
        })?;

        let mapped_def = match type_def {
            TypeDefinition::Struct(s) => {
                let fields = s
                    .fields
                    .iter()
                    .map(|(name, ty)| {
                        let mapped_ty = self.map_type_from_module(module, ty, type_map)?;
                        Ok((name.clone(), mapped_ty))
                    })
                    .collect::<SaResult<Vec<_>>>()?;

                let conforming_to = s
                    .conforming_to
                    .iter()
                    .map(|proto_id| self.import_type_from_module(module, *proto_id, type_map))
                    .collect::<SaResult<Vec<_>>>()?;

                TypeDefinition::Struct(Struct {
                    qualified_name: s.qualified_name.clone(),
                    is_pub: s.is_pub,
                    fields,
                    field_visibility: s.field_visibility.clone(),
                    field_defaults: s.field_defaults.clone(),
                    field_default_thunks: s.field_default_thunks.clone(),
                    attributes: s.attributes.clone(),
                    type_parameters: s.type_parameters.clone(),
                    type_param_bounds: s.type_param_bounds.clone(),
                    generic_field_types: s.generic_field_types.clone(),
                    monomorphization: s.monomorphization.clone(),
                    conforming_to,
                    conforming_to_args: s.conforming_to_args.clone(),
                    methods: Vec::new(),
                    source_module: source_module_path.clone(),
                })
            }
            TypeDefinition::Enum(e) => {
                let variants = e
                    .variants
                    .iter()
                    .map(|(name, fields)| {
                        let mapped_fields = fields
                            .iter()
                            .map(|field_ty| self.map_type_from_module(module, field_ty, type_map))
                            .collect::<SaResult<Vec<_>>>()?;
                        Ok((name.clone(), mapped_fields))
                    })
                    .collect::<SaResult<Vec<_>>>()?;

                let conforming_to = e
                    .conforming_to
                    .iter()
                    .map(|proto_id| self.import_type_from_module(module, *proto_id, type_map))
                    .collect::<SaResult<Vec<_>>>()?;

                TypeDefinition::Enum(Enum {
                    qualified_name: e.qualified_name.clone(),
                    is_pub: e.is_pub,
                    variants,
                    attributes: e.attributes.clone(),
                    type_parameters: e.type_parameters.clone(),
                    type_param_bounds: e.type_param_bounds.clone(),
                    generic_variant_types: e.generic_variant_types.clone(),
                    monomorphization: e.monomorphization.clone(),
                    conforming_to,
                    conforming_to_args: e.conforming_to_args.clone(),
                    methods: Vec::new(),
                    source_module: source_module_path.clone(),
                })
            }
            TypeDefinition::Proto(p) => {
                let bases = p
                    .bases
                    .iter()
                    .map(|base_id| self.import_type_from_module(module, *base_id, type_map))
                    .collect::<SaResult<Vec<_>>>()?;
                let methods = p
                    .methods
                    .iter()
                    .map(|(name, params, return_type)| {
                        let mapped_params = params
                            .iter()
                            .map(|param| self.map_type_from_module(module, param, type_map))
                            .collect::<SaResult<Vec<_>>>()?;
                        let mapped_return = match return_type {
                            Some(ret) => Some(self.map_type_from_module(module, ret, type_map)?),
                            None => None,
                        };
                        Ok((name.clone(), mapped_params, mapped_return))
                    })
                    .collect::<SaResult<Vec<_>>>()?;

                TypeDefinition::Proto(Proto {
                    qualified_name: p.qualified_name.clone(),
                    is_pub: p.is_pub,
                    bases,
                    methods,
                    type_parameters: p.type_parameters.clone(),
                    type_param_bounds: p.type_param_bounds.clone(),
                    method_templates: p.method_templates.clone(),
                    attributes: p.attributes.clone(),
                    foreign_type_tag: p.foreign_type_tag.clone(),
                    foreign_uuid: p.foreign_uuid.clone(),
                    foreign_finalizer: p.foreign_finalizer.clone(),
                })
            }
        };

        self.symbol_table.update_type(new_id, mapped_def);

        // For @foreign protos, also re-synthesize the hidden carrier struct
        // and HostMethod children in the importing module. Without this the
        // importer has no `(carrier_type_id, proto_id, method_hash)` vtable
        // entries keyed by its *local* proto id, and dispatch through
        // `CallProtoMethod` would miss. See
        // `synthesize_foreign_carrier` for the original (declaring-side)
        // logic this mirrors.
        if let Some(TypeDefinition::Proto(p)) = self.symbol_table.get_type_checked(new_id) {
            let foreign_type_tag = p.foreign_type_tag.clone();
            let foreign_uuid = p.foreign_uuid.clone();
            let attributes = p.attributes.clone();
            let proto_qualified_name = p.qualified_name.clone();
            let methods = p.methods.clone();
            if let Some(type_tag) = foreign_type_tag {
                self.import_foreign_carrier(
                    new_id,
                    &proto_qualified_name,
                    &attributes,
                    &methods,
                    &type_tag,
                    foreign_uuid.as_deref(),
                )?;
            }
        }

        Ok(new_id)
    }

    /// Re-synthesise the `__ForeignCarrier_<F>` struct + HostMethod child
    /// symbols for an @foreign proto that was imported into the current
    /// module. This mirrors `synthesize_foreign_carrier` but operates on
    /// already-resolved metadata so the duplicate `seen_foreign_type_tags`
    /// guard does not fire — the duplicate is *intentional* across modules.
    fn import_foreign_carrier(
        &mut self,
        proto_type_id: TypeId,
        proto_qualified_name: &InternedString,
        attributes: &[Attribute],
        methods: &[(InternedString, Vec<Type>, Option<Type>)],
        type_tag: &str,
        _foreign_uuid: Option<&str>,
    ) -> SaResult<()> {
        // Pull the dispatcher name from the proto's @foreign attribute.
        let dispatcher = Self::extract_foreign_attrs(attributes)?
            .and_then(|f| f.dispatcher)
            .ok_or_else(|| {
                SemanticError::Other(format!(
                    "Imported @foreign proto '{}' is missing a dispatcher attribute",
                    proto_qualified_name
                ))
            })?;

        // Derive a stable carrier qualified name from the proto's qualified
        // name. We strip the proto's local name and append the carrier
        // suffix, matching the declaring-side convention so the carrier
        // identity is the same across the declaring module and any
        // importer.
        let proto_local_name = proto_qualified_name
            .as_str()
            .rsplit('.')
            .next()
            .unwrap_or(proto_qualified_name.as_str())
            .to_string();
        let carrier_local_name =
            InternedString::from(format!("__ForeignCarrier_{}", proto_local_name));
        let carrier_qualified_name = InternedString::from(format!(
            "{}{}",
            proto_qualified_name
                .as_str()
                .strip_suffix(&proto_local_name)
                .unwrap_or(proto_qualified_name.as_str()),
            carrier_local_name,
        ));

        // Skip if a carrier with this qualified name already exists in the
        // current module (e.g. importer pulled the same proto twice via
        // different paths).
        if self
            .symbol_table
            .find_symbol_by_qualified_name(&carrier_qualified_name)
            .is_some()
        {
            return Ok(());
        }

        let carrier_struct = Struct {
            qualified_name: carrier_qualified_name.clone(),
            is_pub: false,
            fields: Vec::new(),
            field_visibility: Vec::new(),
            field_defaults: Vec::new(),
            field_default_thunks: Vec::new(),
            attributes: Vec::new(),
            type_parameters: Vec::new(),
            type_param_bounds: Vec::new(),
            generic_field_types: None,
            monomorphization: None,
            conforming_to: vec![proto_type_id],
            conforming_to_args: vec![Vec::new()],
            methods: Vec::new(),
            source_module: None,
        };
        let carrier_type_id = self
            .symbol_table
            .add_type(TypeDefinition::Struct(carrier_struct));

        let carrier_symbol = Symbol::new(
            carrier_local_name,
            carrier_qualified_name.clone(),
            SymbolKind::Type(carrier_type_id),
        );
        self.symbol_table.push_symbol(carrier_symbol);

        for (idx, (method_name, params, return_type)) in methods.iter().enumerate() {
            let return_kind = match return_type {
                None => crate::semantic::ReturnKind::Void,
                Some(Type::Nullable(_)) => crate::semantic::ReturnKind::Optional,
                Some(_) => crate::semantic::ReturnKind::Value,
            };
            let qualified_method_name =
                InternedString::from(format!("{}.{}", carrier_qualified_name, method_name));
            let host_method_symbol = Symbol::new(
                method_name.clone(),
                qualified_method_name,
                SymbolKind::HostMethod {
                    dispatcher_name: InternedString::from(dispatcher.clone()),
                    method_name: method_name.clone(),
                    type_tag: InternedString::from(type_tag.to_string()),
                    param_count: params.len() as u32,
                    return_kind,
                    vtable_slot: idx as u32,
                    return_ty: map_host_return_ty(return_type, &self.symbol_table),
                },
            );
            self.symbol_table.insert_symbol(host_method_symbol);
        }

        self.symbol_table.pop_symbol();

        Ok(())
    }

    pub(super) fn map_type_from_module(
        &mut self,
        module: &Module,
        ty: &Type,
        type_map: &mut std::collections::HashMap<u32, u32>,
    ) -> SaResult<Type> {
        let mapped = match ty {
            Type::Primitive(p) => Type::Primitive(*p),
            Type::Reference(inner) => Type::Reference(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::RefMut(inner) => Type::RefMut(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::RetainedReference(inner) => Type::RetainedReference(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::Array(inner) => Type::Array(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::BoxType(inner) => Type::BoxType(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::HandleType(inner) => Type::HandleType(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::Nullable(inner) => Type::Nullable(Box::new(
                self.map_type_from_module(module, inner, type_map)?,
            )),
            Type::Struct(id) => {
                let new_id = self.import_type_from_module(module, *id, type_map)?;
                Type::Struct(new_id)
            }
            Type::Enum(id) => {
                let new_id = self.import_type_from_module(module, *id, type_map)?;
                Type::Enum(new_id)
            }
            Type::Proto(id) => {
                let new_id = self.import_type_from_module(module, *id, type_map)?;
                Type::Proto(new_id)
            }
            Type::ProtoGeneric { base, args } => {
                let new_base = self.import_type_from_module(module, *base, type_map)?;
                let mapped_args = args
                    .iter()
                    .map(|a| self.map_type_from_module(module, a, type_map))
                    .collect::<SaResult<Vec<_>>>()?;
                Type::ProtoGeneric {
                    base: new_base,
                    args: mapped_args,
                }
            }
            Type::Function {
                params,
                return_type,
            } => Type::Function {
                params: params
                    .iter()
                    .map(|p| self.map_type_from_module(module, p, type_map))
                    .collect::<SaResult<Vec<_>>>()?,
                return_type: Box::new(self.map_type_from_module(module, return_type, type_map)?),
            },
            Type::Tuple(elements) => Type::Tuple(
                elements
                    .iter()
                    .map(|t| self.map_type_from_module(module, t, type_map))
                    .collect::<SaResult<Vec<_>>>()?,
            ),
            Type::Map(k, v) => Type::Map(
                Box::new(self.map_type_from_module(module, k, type_map)?),
                Box::new(self.map_type_from_module(module, v, type_map)?),
            ),
        };

        Ok(mapped)
    }
}

fn map_host_return_ty(
    return_type: &Option<Type>,
    symbol_table: &crate::semantic::SymbolTable,
) -> crate::semantic::HostReturnTy {
    use crate::semantic::HostReturnTy as H;

    fn map_ty(ty: &Type, symbol_table: &crate::semantic::SymbolTable) -> H {
        match ty {
            Type::Primitive(PrimitiveType::Unit) => H::Void,
            Type::Primitive(
                PrimitiveType::Int
                | PrimitiveType::I8
                | PrimitiveType::U8
                | PrimitiveType::I16
                | PrimitiveType::U16
                | PrimitiveType::I32
                | PrimitiveType::U32
                | PrimitiveType::I64
                | PrimitiveType::U64,
            ) => H::Int,
            Type::Primitive(PrimitiveType::Float) => H::Float,
            Type::Primitive(PrimitiveType::Bool) => H::Bool,
            Type::Primitive(PrimitiveType::String) => H::String,
            Type::Nullable(inner) => H::Optional(Box::new(map_ty(inner, symbol_table))),
            Type::Array(inner) => H::Array(Box::new(map_ty(inner, symbol_table))),
            // Wrappers share the existing host descriptor. Retained results
            // are normalized separately and must have an owned backing cell.
            Type::BoxType(inner)
            | Type::Reference(inner)
            | Type::RetainedReference(inner)
            | Type::HandleType(inner) => map_ty(inner, symbol_table),
            Type::Proto(type_id) => {
                if let Some(TypeDefinition::Proto(proto)) =
                    symbol_table.types.get(*type_id as usize)
                    && let Some(type_tag) = &proto.foreign_type_tag
                {
                    H::Foreign {
                        type_tag: type_tag.clone(),
                    }
                } else {
                    H::Void
                }
            }
            _ => H::Void,
        }
    }

    match return_type {
        Some(ty) => map_ty(ty, symbol_table),
        None => H::Void,
    }
}
