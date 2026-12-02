use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::ast::{Expression, FunctionCall, Identifier};
use crate::bytecode::Instruction;
use crate::errors::{SemanticError, SourcePos};
use crate::intern::InternedString;
use crate::semantic::{PrimitiveType, SymbolId, SymbolKind, Type, TypeDefinition, TypeId};

use super::{Generator, SaResult};

/// Type alias for call arguments
type CallArgs = Vec<(Option<Identifier>, Expression)>;

impl Generator {
    fn method_has_self_receiver(function_def: &crate::semantic::Function) -> bool {
        function_def
            .param_names
            .first()
            .is_some_and(|name| name.as_str() == "self")
    }

    fn receiver_compatible(actual: &Type, expected: &Type) -> bool {
        match expected {
            Type::RetainedReference(expected_inner) => matches!(
                actual,
                Type::RetainedReference(actual_inner) | Type::BoxType(actual_inner)
                    if actual_inner == expected_inner
            ),
            Type::BoxType(expected_inner) => {
                matches!(actual, Type::BoxType(actual_inner) if actual_inner.as_ref() == expected_inner.as_ref())
            }
            // `ref self` (read-only) auto-borrows from any borrow/box/value of Self.
            Type::Reference(expected_inner) => match actual {
                Type::Reference(actual_inner)
                | Type::RefMut(actual_inner)
                | Type::RetainedReference(actual_inner)
                | Type::BoxType(actual_inner) => actual_inner.as_ref() == expected_inner.as_ref(),
                other => other == expected_inner.as_ref(),
            },
            // `refmut self` (mutable) accepts a `refmut`/`box` handle or a value place
            // (mutability of a value place is checked at the call site), but NOT `ref`.
            Type::RefMut(expected_inner) => match actual {
                Type::RefMut(actual_inner)
                | Type::BoxType(actual_inner)
                | Type::RetainedReference(actual_inner) => {
                    actual_inner.as_ref() == expected_inner.as_ref()
                }
                Type::Reference(_) => false,
                other => other == expected_inner.as_ref(),
            },
            other => actual == other,
        }
    }

    fn validate_receiver_type(
        &self,
        object_ty: &Type,
        function_def: &crate::semantic::Function,
        method_name: &str,
        line: usize,
        col: usize,
    ) -> SaResult<()> {
        let Some(expected_receiver) = function_def.params.first() else {
            return Err(SemanticError::Other(format!(
                "Method '{}' has no receiver parameter at line {} column {}",
                method_name, line, col
            )));
        };

        if !Self::receiver_compatible(object_ty, expected_receiver) {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("receiver type {}", self.type_to_string(expected_receiver)),
                rhs: format!(
                    "receiver expression type {}",
                    self.type_to_string(object_ty)
                ),
                pos: SourcePos::at(line, col),
            });
        }

        Ok(())
    }

    pub(in crate::bytecode::codegen) fn generate_bitwise_protocol_call(
        &mut self,
        operand_ty: &Type,
        operator: &crate::lexer::TokenType,
        line: usize,
        col: usize,
    ) -> SaResult<Type> {
        let (proto_name, method_name) = match operator {
            crate::lexer::TokenType::Ampersand => ("BitAnd", "bitand"),
            crate::lexer::TokenType::Pipe => ("BitOr", "bitor"),
            crate::lexer::TokenType::Caret => ("BitXor", "bitxor"),
            _ => unreachable!(),
        };
        let type_id = match operand_ty {
            Type::Struct(id) | Type::Enum(id) => *id,
            _ => unreachable!(),
        };
        let qualified_proto_name = format!("builtin.{}", proto_name);
        let proto_id = match self
            .symbol_table
            .find_symbol_by_qualified_name(&qualified_proto_name)
            .map(|symbol| symbol.kind.clone())
        {
            Some(SymbolKind::Type(id))
                if matches!(self.symbol_table.get_type(id), TypeDefinition::Proto(_)) =>
            {
                id
            }
            _ => {
                return Err(SemanticError::Other(format!(
                    "Builtin operator protocol '{}' is unavailable",
                    proto_name
                )));
            }
        };
        let conforms = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Struct(definition) => definition.conforming_to.contains(&proto_id),
            TypeDefinition::Enum(definition) => definition.conforming_to.contains(&proto_id),
            TypeDefinition::Proto(_) => false,
        };
        if !conforms {
            return Err(SemanticError::Other(format!(
                "Type '{}' does not conform to '{}' for bitwise operator at line {} column {}",
                operand_ty.to_string(),
                proto_name,
                line,
                col
            )));
        }

        let field = Identifier {
            name: method_name.into(),
            line,
            col,
        };
        if let Some(type_symbol_id) = self.symbol_table.find_symbol_for_type(type_id)
            && let Ok((method_symbol_id, function_def)) =
                self.resolve_method(type_symbol_id, &field)
        {
            let expected_params = [
                Type::Reference(Box::new(operand_ty.clone())),
                operand_ty.clone(),
            ];
            if function_def.params != expected_params || function_def.return_type != *operand_ty {
                return Err(SemanticError::Other(format!(
                    "Method '{}.{}' must have signature fn(ref self, rhs: Self) -> Self",
                    operand_ty.to_string(),
                    method_name
                )));
            }
            self.builder.call(method_symbol_id);
            return Ok(operand_ty.clone());
        }

        let (module_path, type_name, function_def, mapped_return_type) =
            self.resolve_external_method(type_id, &field)?;
        let imported_module = self.imported_modules.get(&module_path).unwrap().clone();
        let mut type_map = std::collections::HashMap::new();
        let mapped_params = function_def
            .params
            .iter()
            .map(|param| self.map_type_from_module(&imported_module, param, &mut type_map))
            .collect::<SaResult<Vec<_>>>()?;
        let expected_params = [
            Type::Reference(Box::new(operand_ty.clone())),
            operand_ty.clone(),
        ];
        if mapped_params != expected_params || mapped_return_type != *operand_ty {
            return Err(SemanticError::Other(format!(
                "Method '{}.{}' must have signature fn(ref self, rhs: Self) -> Self",
                type_name, method_name
            )));
        }
        let module_path_idx = self.add_string_constant(&module_path);
        let qualified_method_name = format!("{}.{}", type_name, method_name);
        let method_name_idx = self.add_string_constant(&qualified_method_name);
        self.builder.call_external(module_path_idx, method_name_idx);
        Ok(operand_ty.clone())
    }

    /// Main entry point for generating function calls.
    /// Dispatches to specialized handlers based on the callee expression type.
    pub(crate) fn generate_function_call(&mut self, call: FunctionCall) -> SaResult<Type> {
        let callee_expr = *call.callee;
        let arguments = call.arguments;
        let (call_line, call_col) = callee_expr.get_pos();
        let call_name = callee_expr.get_name();

        // Handle generic instantiation: Container<int>(value) or identity<int>(42)
        if let Expression::GenericInstantiation { base, type_args } = &callee_expr {
            return self.generate_generic_instantiation_call(
                base,
                type_args,
                callee_expr.clone(),
                arguments,
                call_line,
                call_col,
            );
        }

        // Handle a turbofish through a qualified path: `lib.identity<int>(4)`
        // or `holder.pick<int>(7)`.
        if let Expression::QualifiedGenericInstantiation {
            object,
            field,
            type_args,
        } = &callee_expr
        {
            return self.generate_qualified_generic_call(
                object, field, type_args, arguments, call_line, call_col,
            );
        }

        // Handle field-call (method or static method)
        if let Expression::FieldAccess { object, field } = &callee_expr {
            return self.generate_field_access_call(
                object,
                field,
                callee_expr.clone(),
                arguments,
                call_line,
                call_col,
            );
        }

        // Non-field callee: top-level function, constructor, or intrinsic
        self.generate_simple_call(call_name, arguments, call_line, call_col)
    }

    /// `lib.Wrapper<int>(41)` — construct an imported generic *type*.
    ///
    /// Returns `None` when `<module>.<field>` does not name a type, so the
    /// caller can fall through to the generic-*function* request path. Without
    /// this the qualifier was always read as a function and the diagnostic was
    /// the misleading `Function not found: Wrapper<int>`
    /// (`specs/language-gaps.md` #29).
    fn try_generate_qualified_generic_type_construction(
        &mut self,
        module_ident: &Identifier,
        field: &Identifier,
        type_args: &[crate::ast::Type],
        arguments: &CallArgs,
    ) -> SaResult<Option<Type>> {
        let qualified = InternedString::from(format!("{}.{}", module_ident.name, field.name));
        if self
            .resolve_qualified_type_name(&qualified, field.line, field.col)
            .is_err()
        {
            return Ok(None);
        }

        let base = Identifier {
            name: qualified,
            line: field.line,
            col: field.col,
        };
        let parsed_type = crate::ast::Type::Generic {
            base: base.clone(),
            type_args: type_args.to_vec(),
        };
        let ty = self.get_semantic_type(&parsed_type)?;
        let Type::Struct(struct_type_id) = ty else {
            // Generic enums are reached as `lib.Opt<int>.Just(..)`, a field
            // access over this expression rather than a call of it.
            return Ok(None);
        };

        let callee = Expression::GenericInstantiation {
            base,
            type_args: type_args.to_vec(),
        };
        let result = self.generate_struct_from_call(
            FunctionCall {
                callee: Box::new(callee),
                arguments: arguments.clone(),
            },
            struct_type_id,
        )?;
        Ok(Some(result))
    }

    /// Handles a turbofish reached through a qualified path:
    /// `lib.identity<int>(4)` (cross-module generic function) or
    /// `holder.pick<int>(7)` (generic method, local or imported).
    ///
    /// A cross-module generic cannot be monomorphized here: the body names
    /// symbols from its defining module, so it is *requested* from that module
    /// (see `xgeneric.rs`) and reached with `CallExternal`.
    fn generate_qualified_generic_call(
        &mut self,
        object: &Expression,
        field: &Identifier,
        type_args: &[crate::ast::Type],
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        if let Expression::Identifier(ident) = object
            && let Some(module_path) = self.module_path_for_identifier(ident)
        {
            // `lib.Wrapper<int>(..)` names an imported *type*, not a generic
            // function. It resolves exactly as it does in type position
            // (`fn take(w: lib.Wrapper<int>)`), which imports the base
            // declaration and monomorphizes it; construction is then ordinary.
            if let Some(result) = self.try_generate_qualified_generic_type_construction(
                ident, field, type_args, &arguments,
            )? {
                return Ok(result);
            }

            return self.generate_external_generic_function_call(
                &module_path,
                None,
                field,
                type_args,
                arguments,
                call_line,
                call_col,
            );
        }

        // Generic method: `receiver.method<T>(args)`. The receiver must be on
        // the stack before the arguments.
        let object_ty = self.generate_expression(object.clone())?;
        let type_id = match &object_ty {
            Type::Reference(inner)
            | Type::RefMut(inner)
            | Type::BoxType(inner)
            | Type::RetainedReference(inner) => match inner.as_ref() {
                Type::Struct(id) | Type::Enum(id) => Some(*id),
                _ => None,
            },
            Type::Struct(id) | Type::Enum(id) => Some(*id),
            _ => None,
        };

        let type_id = type_id.ok_or_else(|| SemanticError::FunctionNotFound {
            name: format!("{}<...>", field.name),
            pos: field.pos(),
        })?;

        let (source_module, type_name) = match self.symbol_table.get_type(type_id) {
            TypeDefinition::Struct(s) => (
                s.source_module.clone(),
                Self::last_path_segment(&s.qualified_name),
            ),
            TypeDefinition::Enum(e) => (
                e.source_module.clone(),
                Self::last_path_segment(&e.qualified_name),
            ),
            TypeDefinition::Proto(_) => {
                return Err(SemanticError::FunctionNotFound {
                    name: format!("{}<...>", field.name),
                    pos: field.pos(),
                });
            }
        };

        if let Some(module_path) = source_module.filter(|p| *p != self._current_module_path) {
            return self.generate_external_generic_function_call(
                &module_path,
                Some(type_name),
                field,
                type_args,
                arguments,
                call_line,
                call_col,
            );
        }

        // Same-module generic method: monomorphize locally.
        let resolved_type_args = self.resolve_type_args(type_args)?;

        // A monomorphized receiver keeps its methods on the base declaration,
        // and the method's own type arguments follow the type's.
        if let Some((_base_symbol_id, (symbol_id, mono))) =
            self.resolve_monomorphized_method(type_id, field, &resolved_type_args, &arguments)?
        {
            let param_default_thunks = mono.default_thunks_skipping(1);
            let ordered_exprs = self.process_arguments(
                &format!("{}.{}", type_name, field.name),
                call_line,
                call_col,
                arguments,
                &mono.param_names[1..],
                &param_default_thunks,
                None,
            )?;
            self.push_typed_argument_list(ordered_exprs, &mono.params[1..], call_line, call_col)?;
            self.builder.call(symbol_id);
            return Ok(mono.return_type.clone());
        }

        let type_symbol_id = self
            .symbol_table
            .find_symbol_for_type(type_id)
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            })?;
        let (method_symbol_id, _function_def) = self.resolve_method(type_symbol_id, field)?;
        let func_id = self
            .symbol_table
            .get_symbol(method_symbol_id)
            .and_then(|s| s.get_func_id())
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            })?;

        let (_addr, mono_func_id, symbol_id) = self.monomorphize_function(
            func_id,
            resolved_type_args,
            &field.name,
            field.line,
            field.col,
        )?;
        let mono = self.symbol_table.get_function(mono_func_id).clone();

        let param_default_thunks = mono.default_thunks_skipping(1);
        let ordered_exprs = self.process_arguments(
            &format!("{}.{}", type_name, field.name),
            call_line,
            call_col,
            arguments,
            &mono.param_names[1..],
            &param_default_thunks,
            None,
        )?;
        self.push_typed_argument_list(ordered_exprs, &mono.params[1..], call_line, call_col)?;
        self.builder.call(symbol_id);

        Ok(mono.return_type.clone())
    }

    fn last_path_segment(qualified_name: &InternedString) -> InternedString {
        match qualified_name.rsplit_once('.') {
            Some((_, last)) => InternedString::from(last),
            None => qualified_name.clone(),
        }
    }

    /// The module path an identifier denotes, when it is an import binding.
    fn module_path_for_identifier(&self, ident: &Identifier) -> Option<InternedString> {
        let sym_id = self.symbol_table.find_symbol_in_scope(&ident.name)?;
        let sym = self.symbol_table.get_symbol(sym_id)?;
        let SymbolKind::Module(module_id) = sym.kind else {
            return None;
        };
        Some(self.symbol_table.get_module(module_id)?.path.clone())
    }

    /// Request an instantiation from the defining module and emit the call.
    #[allow(clippy::too_many_arguments)]
    fn generate_external_generic_function_call(
        &mut self,
        module_path: &InternedString,
        owner_type: Option<InternedString>,
        field: &Identifier,
        type_args: &[crate::ast::Type],
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let resolved_type_args = self.resolve_type_args(type_args)?;
        let symbol_name = self.request_external_instantiation(
            module_path,
            owner_type.clone(),
            &field.name,
            &resolved_type_args,
            call_line,
            call_col,
        )?;

        self.emit_external_instantiated_call(
            module_path,
            &symbol_name,
            owner_type.is_some(),
            &field.name,
            arguments,
            call_line,
            call_col,
        )
    }

    /// Emit arguments and the `CallExternal` for an already-materialized
    /// cross-module instantiation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_external_instantiated_call(
        &mut self,
        module_path: &InternedString,
        symbol_name: &InternedString,
        has_self_receiver: bool,
        call_name: &InternedString,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let imported_module = self
            .imported_modules
            .get(module_path)
            .ok_or_else(|| {
                SemanticError::Other(format!(
                    "Module '{}' not found in imported modules",
                    module_path
                ))
            })?
            .clone();

        let func_id = super::xgeneric::module_member_func_id(&imported_module, symbol_name)
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: symbol_name.to_string(),
                pos: SourcePos::at(call_line, call_col),
            })?;
        let function_def = imported_module.functions[func_id as usize].clone();

        let mut type_map = std::collections::HashMap::new();
        let mapped_params: Vec<Type> = function_def
            .params
            .iter()
            .map(|p| self.map_type_from_module(&imported_module, p, &mut type_map))
            .collect::<SaResult<Vec<_>>>()?;
        let mapped_return =
            self.map_type_from_module(&imported_module, &function_def.return_type, &mut type_map)?;

        let skip = if has_self_receiver { 1 } else { 0 };
        let param_default_thunks = function_def.default_thunks_skipping(skip);
        let ordered_exprs = self.process_arguments(
            call_name,
            call_line,
            call_col,
            arguments,
            &function_def.param_names[skip..],
            &param_default_thunks,
            Some(module_path),
        )?;
        self.push_typed_argument_list(ordered_exprs, &mapped_params[skip..], call_line, call_col)?;

        let module_path_idx = self.add_string_constant(module_path);
        let symbol_name_idx = self.add_string_constant(symbol_name);
        self.builder.call_external(module_path_idx, symbol_name_idx);

        Ok(mapped_return)
    }

    /// Cross-module generic call without a turbofish: infer the type arguments
    /// from the argument expressions, then request the instantiation from the
    /// defining module. Mirrors `generate_inferred_generic_call`, including its
    /// deliberately narrow rule that every parameter must name a type parameter
    /// directly.
    #[allow(clippy::too_many_arguments)]
    fn generate_inferred_external_generic_call(
        &mut self,
        module_path: &InternedString,
        owner_type: Option<InternedString>,
        field: &Identifier,
        function_def: &crate::semantic::Function,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let call_name = format!("{}.{}", module_path, field.name);

        let Some(generic_param_types) = function_def.generic_param_types.as_ref() else {
            return Err(Self::explicit_type_args_required(
                &call_name, call_line, call_col,
            ));
        };

        let skip = if owner_type.is_some() { 1 } else { 0 };
        let mut param_slots: Vec<InternedString> = Vec::with_capacity(generic_param_types.len());
        for parsed in generic_param_types.iter().skip(skip) {
            let crate::ast::Type::Identifier(ident) = parsed else {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            };
            if !function_def.type_parameters.contains(&ident.name) {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            }
            param_slots.push(ident.name.clone());
        }

        let ordered_exprs = self.process_arguments(
            &call_name,
            call_line,
            call_col,
            arguments,
            &function_def.param_names[skip..],
            &vec![None; function_def.param_names.len().saturating_sub(skip)],
            None,
        )?;

        if ordered_exprs.len() != param_slots.len() {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("{} args expected", param_slots.len()),
                rhs: format!("{} provided", ordered_exprs.len()),
                pos: SourcePos::at(call_line, call_col),
            });
        }

        // Emit the arguments first (they must sit on the stack below the call)
        // and pin each type parameter as we go.
        let mut bindings: std::collections::HashMap<InternedString, Type> =
            std::collections::HashMap::new();
        for (arg_slot, slot) in ordered_exprs.into_iter().zip(param_slots.iter()) {
            let super::args::ArgSlot::Provided(expr) = arg_slot else {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            };
            let move_info = self.compute_move_info(&expr);
            let arg_ty = self.generate_expression_with_expected_type(expr, None)?;
            if let Some((id, is_param)) = move_info {
                if is_param {
                    self.mark_param_moved(id);
                } else {
                    self.mark_variable_moved(id);
                }
            }

            match bindings.get(slot) {
                None => {
                    bindings.insert(slot.clone(), arg_ty);
                }
                Some(bound) if *bound == arg_ty => {}
                Some(bound) => {
                    return Err(SemanticError::TypeMismatch {
                        lhs: format!(
                            "type parameter '{}' of '{}' already inferred as {}",
                            slot,
                            call_name,
                            self.type_to_string(bound)
                        ),
                        rhs: format!("argument of type {}", self.type_to_string(&arg_ty)),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
            }
        }

        let mut type_args = Vec::with_capacity(function_def.type_parameters.len());
        for name in function_def.type_parameters.iter() {
            let Some(ty) = bindings.get(name) else {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            };
            type_args.push(ty.clone());
        }

        let symbol_name = self.request_external_instantiation(
            module_path,
            owner_type,
            &field.name,
            &type_args,
            call_line,
            call_col,
        )?;

        let imported_module = self
            .imported_modules
            .get(module_path)
            .ok_or_else(|| {
                SemanticError::Other(format!(
                    "Module '{}' not found in imported modules",
                    module_path
                ))
            })?
            .clone();
        let mono_func_id = super::xgeneric::module_member_func_id(&imported_module, &symbol_name)
            .ok_or_else(|| SemanticError::FunctionNotFound {
            name: symbol_name.to_string(),
            pos: SourcePos::at(call_line, call_col),
        })?;
        let mut type_map = std::collections::HashMap::new();
        let mapped_return = self.map_type_from_module(
            &imported_module,
            &imported_module.functions[mono_func_id as usize]
                .return_type
                .clone(),
            &mut type_map,
        )?;

        let module_path_idx = self.add_string_constant(module_path);
        let symbol_name_idx = self.add_string_constant(&symbol_name);
        self.builder.call_external(module_path_idx, symbol_name_idx);

        Ok(mapped_return)
    }

    /// Handles generic instantiation calls like `identity<int>(42)` or `Container<int>(value)`
    fn generate_generic_instantiation_call(
        &mut self,
        base: &Identifier,
        type_args: &[crate::ast::Type],
        callee_expr: Expression,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let symbol_id = self.require_symbol_in_scope(&base.name, base.line, base.col)?;

        let symbol = self.symbol_table.get_symbol(symbol_id).unwrap();
        let symbol_kind = symbol.kind.clone();

        match symbol_kind {
            SymbolKind::Function { func_id, .. } => {
                self.generate_generic_function_call(func_id, base, type_args, arguments)
            }
            SymbolKind::Type(type_id)
                if matches!(
                    self.symbol_table.get_type(type_id),
                    TypeDefinition::Struct(_)
                ) =>
            {
                self.generate_generic_struct_instantiation(
                    base,
                    type_args,
                    callee_expr,
                    arguments,
                    call_line,
                    call_col,
                )
            }
            SymbolKind::Type(type_id)
                if matches!(self.symbol_table.get_type(type_id), TypeDefinition::Enum(_)) =>
            {
                self.generate_generic_enum_instantiation(
                    base,
                    type_args,
                    callee_expr,
                    arguments,
                    call_line,
                    call_col,
                )
            }
            _ => Err(SemanticError::TypeMismatch {
                lhs: "function or struct".to_string(),
                rhs: format!("symbol kind: {:?}", symbol.kind),
                pos: base.pos(),
            }),
        }
    }

    /// Handles generic function calls like `identity<int>(42)`
    fn generate_generic_function_call(
        &mut self,
        func_id: u32,
        base: &Identifier,
        type_args: &[crate::ast::Type],
        arguments: CallArgs,
    ) -> SaResult<Type> {
        let resolved_type_args = self.resolve_type_args(type_args)?;

        let (_addr, mono_func_id, symbol_id) = self.monomorphize_function(
            func_id,
            resolved_type_args,
            &base.name,
            base.line,
            base.col,
        )?;

        let function_def = self.symbol_table.get_function(mono_func_id).clone();
        let ret_type = function_def.return_type.clone();

        let ordered_exprs = self.process_arguments(
            &base.name,
            base.line,
            base.col,
            arguments,
            &function_def.param_names,
            &function_def.param_default_thunks,
            None,
        )?;

        self.push_typed_argument_list(ordered_exprs, &function_def.params, base.line, base.col)?;

        // A monomorphized *intrinsic* generic (e.g. `min<float>`) has no
        // generated body — the concrete instantiation exists only to carry the
        // substituted signature. Lower it to the host intrinsic directly,
        // mirroring the non-generic intrinsic path in `generate_simple_call`.
        if let Some(intrinsic_name) = &function_def.intrinsic_name {
            let string_id = self.add_string_constant(intrinsic_name);
            self.builder.call_host_function(string_id);
            self.normalize_retained_result(&ret_type);
        } else {
            self.builder.call(symbol_id);
        }
        Ok(ret_type)
    }

    /// Handles generic struct instantiation like `Container<int>(value)`
    fn generate_generic_struct_instantiation(
        &mut self,
        base: &Identifier,
        type_args: &[crate::ast::Type],
        callee_expr: Expression,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let parsed_type = crate::ast::Type::Generic {
            base: base.clone(),
            type_args: type_args.to_vec(),
        };
        let ty = self.get_semantic_type(&parsed_type)?;

        if let Type::Struct(struct_type_id) = ty {
            self.generate_struct_from_call(
                FunctionCall {
                    callee: Box::new(callee_expr),
                    arguments,
                },
                struct_type_id,
            )
        } else {
            Err(SemanticError::TypeMismatch {
                lhs: "struct".to_string(),
                rhs: ty.to_string(),
                pos: SourcePos::at(call_line, call_col),
            })
        }
    }

    /// Handles generic enum instantiation like `Option<int>.Some(42)`
    fn generate_generic_enum_instantiation(
        &mut self,
        base: &Identifier,
        type_args: &[crate::ast::Type],
        callee_expr: Expression,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let parsed_type = crate::ast::Type::Generic {
            base: base.clone(),
            type_args: type_args.to_vec(),
        };
        let ty = self.get_semantic_type(&parsed_type)?;

        if let Type::Enum(enum_type_id) = ty {
            self.generate_enum_variant_from_call(callee_expr, arguments, enum_type_id)
        } else {
            Err(SemanticError::TypeMismatch {
                lhs: "enum".to_string(),
                rhs: ty.to_string(),
                pos: SourcePos::at(call_line, call_col),
            })
        }
    }

    /// Handles field access calls (method calls, static methods, enum variants)
    fn generate_field_access_call(
        &mut self,
        object: &Box<Expression>,
        field: &Identifier,
        callee_expr: Expression,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        // Case 1: Generic type method/variant like `Option<int>.Some(...)`
        if let Expression::GenericInstantiation { base, type_args } = object.as_ref()
            && let Some(result) = self.try_generate_generic_type_member_call(
                base,
                type_args,
                callee_expr.clone(),
                arguments.clone(),
            )?
        {
            return Ok(result);
        }

        // Case 1b: static method or variant on an *imported* generic type,
        // `lib.Wrapper<int>.make(..)`. Request the instantiation, then reach it
        // through the ordinary cross-module static path — the instantiation is
        // exported from its defining module under the name `Wrapper<int>`.
        if let Expression::QualifiedGenericInstantiation {
            object: module_expr,
            field: type_field,
            type_args,
        } = object.as_ref()
            && let Expression::Identifier(module_ident) = module_expr.as_ref()
            && self.module_path_for_identifier(module_ident).is_some()
        {
            let qualified =
                InternedString::from(format!("{}.{}", module_ident.name, type_field.name));
            if self
                .resolve_qualified_type_name(&qualified, type_field.line, type_field.col)
                .is_ok()
            {
                let parsed_type = crate::ast::Type::Generic {
                    base: Identifier {
                        name: qualified,
                        line: type_field.line,
                        col: type_field.col,
                    },
                    type_args: type_args.clone(),
                };
                let instantiated = self.get_semantic_type(&parsed_type)?;
                let instantiated_name = match instantiated {
                    Type::Struct(id) | Type::Enum(id) => match self.symbol_table.get_type(id) {
                        TypeDefinition::Struct(s) => {
                            Some(Self::last_path_segment(&s.qualified_name))
                        }
                        TypeDefinition::Enum(e) => Some(Self::last_path_segment(&e.qualified_name)),
                        TypeDefinition::Proto(_) => None,
                    },
                    _ => None,
                };
                if let Some(instantiated_name) = instantiated_name {
                    let type_ident = Identifier {
                        name: instantiated_name,
                        line: type_field.line,
                        col: type_field.col,
                    };
                    if let Some(result) = self.try_generate_cross_module_static_call(
                        module_ident,
                        &type_ident,
                        field,
                        callee_expr.clone(),
                        arguments.clone(),
                    )? {
                        return Ok(result);
                    }
                }
            }
        }

        // Case 2: Module member call like `module.func(...)`
        // When identifier is also a local variable, only skip module lookup if the
        // field name is a valid method on the variable's type (prefer instance methods).
        if let Expression::Identifier(ident) = object.as_ref() {
            let mut skip_module = false;
            if let Some(scope) = self.local_scope.as_ref() {
                let var_type = scope
                    .find_variable(&ident.name)
                    .map(|id| scope.get_variable_type(id))
                    .or_else(|| {
                        scope
                            .find_param(&ident.name)
                            .map(|id| scope.get_param_type(id))
                    });
                if let Some(ty) = var_type {
                    // Check if the field name is a valid method on this type
                    let deref_ty = match ty {
                        Type::BoxType(inner) => *inner,
                        Type::Reference(inner)
                        | Type::RefMut(inner)
                        | Type::RetainedReference(inner) => *inner,
                        other => other,
                    };
                    if let Type::Array(_) = deref_ty {
                        // Array builtin methods
                        let array_methods = [
                            "len", "get", "slice", "push", "pop", "clear", "set", "insert",
                            "remove", "index_of", "join", "map", "filter", "reduce", "for_each",
                            "find", "any", "all",
                        ];
                        if array_methods.contains(&field.name.as_str()) {
                            skip_module = true;
                        }
                    }
                    // For struct types, any field name is potentially a method
                    if let Type::Struct(_) = deref_ty {
                        skip_module = true;
                    }
                }
            }
            if !skip_module
                && let Some(result) = self.try_generate_module_call(
                    ident,
                    field,
                    arguments.clone(),
                    call_line,
                    call_col,
                )?
            {
                return Ok(result);
            }
        }

        // Case 3: Static method or enum variant like `Type.method(...)` or `Enum.Variant(...)`
        if let Expression::Identifier(ident) = object.as_ref()
            && let Some(result) =
                self.try_generate_static_call(ident, field, callee_expr.clone(), arguments.clone())?
        {
            return Ok(result);
        }

        // Case 3b: Cross-module static method or enum variant like `module.Type.method(...)` or `module.Enum.Variant(...)`
        if let Expression::FieldAccess {
            object: inner_obj,
            field: type_field,
        } = object.as_ref()
            && let Expression::Identifier(module_ident) = inner_obj.as_ref()
            && let Some(result) = self.try_generate_cross_module_static_call(
                module_ident,
                type_field,
                field,
                callee_expr.clone(),
                arguments.clone(),
            )?
        {
            return Ok(result);
        }

        // Case 4: Instance method call like `obj.method(...)`
        self.generate_instance_method_call(object, field, arguments, call_line, call_col)
    }

    /// Tries to generate a call on a generic type member (e.g., `Option<int>.Some(42)`)
    fn try_generate_generic_type_member_call(
        &mut self,
        base: &Identifier,
        type_args: &[crate::ast::Type],
        callee_expr: Expression,
        arguments: CallArgs,
    ) -> SaResult<Option<Type>> {
        if base.name.contains('.') {
            // Imported generic type reached as `lib.Wrapper<int>.member(..)`.
            if self
                .resolve_qualified_type_name(&base.name, base.line, base.col)
                .is_err()
            {
                return Ok(None);
            }
        } else if self.symbol_table.find_type_in_scope(&base.name).is_none() {
            return Ok(None);
        }

        let parsed_type = crate::ast::Type::Generic {
            base: base.clone(),
            type_args: type_args.to_vec(),
        };
        let concrete_ty = self.get_semantic_type(&parsed_type)?;

        if let Type::Enum(type_id) = concrete_ty {
            // Extract the field name from callee_expr to check if it's a variant
            let field_name = if let Expression::FieldAccess { field, .. } = &callee_expr {
                Some(field.name.clone())
            } else {
                None
            };

            let is_variant = field_name
                .as_ref()
                .map_or(true, |name| self.is_enum_variant(type_id, name));

            if is_variant {
                return Ok(Some(self.generate_enum_variant_from_call(
                    callee_expr,
                    arguments,
                    type_id,
                )?));
            }

            // Not a variant — try static method call on the generic enum
            if let Some(field_ident) = if let Expression::FieldAccess { field, .. } = &callee_expr {
                Some(field.clone())
            } else {
                None
            } {
                let result =
                    self.generate_static_type_method_call(base, &field_ident, arguments)?;
                return Ok(Some(result));
            }

            return Ok(None);
        }

        // Static method on a generic struct (or a generic enum member that is
        // not a variant): the monomorphized type has no symbol of its own, so
        // resolve on the base declaration and monomorphize at the instantiated
        // type arguments.
        let type_id = match concrete_ty {
            Type::Struct(id) | Type::Enum(id) => id,
            _ => return Ok(None),
        };
        let Expression::FieldAccess { field, .. } = &callee_expr else {
            return Ok(None);
        };
        let field = field.clone();
        let Some((_base_symbol_id, (symbol_id, mono))) =
            self.resolve_monomorphized_method(type_id, &field, &[], &arguments)?
        else {
            return Ok(None);
        };

        if mono.is_associated_value {
            return Err(SemanticError::Other(format!(
                "Associated value '{}.{}' is accessed without parentheses",
                base.name, field.name
            )));
        }
        if Self::method_has_self_receiver(&mono) {
            return Err(SemanticError::Other(format!(
                "Instance method '{}.{}' cannot be called as a static method",
                base.name, field.name
            )));
        }

        let ordered_exprs = self.process_arguments(
            &format!("{}.{}", base.name, field.name),
            field.line,
            field.col,
            arguments,
            &mono.param_names,
            &mono.default_thunks_skipping(0),
            None,
        )?;
        self.push_typed_argument_list(ordered_exprs, &mono.params, field.line, field.col)?;
        self.builder.call(symbol_id);

        Ok(Some(mono.return_type.clone()))
    }

    /// Tries to generate a module member call (e.g., `io.println(...)`)
    /// Returns Some(return_type) if successful, None if this is not a module call
    fn try_generate_module_call(
        &mut self,
        ident: &Identifier,
        field: &Identifier,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Option<Type>> {
        // Check if the identifier refers to a module
        let Some(sym_id) = self.symbol_table.find_symbol_in_scope(&ident.name) else {
            return Ok(None);
        };
        let Some(sym) = self.symbol_table.get_symbol(sym_id) else {
            return Ok(None);
        };
        let SymbolKind::Module(module_id) = sym.kind else {
            return Ok(None);
        };
        let Some(module_info) = self.symbol_table.get_module(module_id) else {
            return Ok(None);
        };

        let module_path = module_info.path.clone();

        // Look up the member in the imported module
        let Some(member_symbol) = self.resolve_module_member(&module_path, &field.name) else {
            return Err(SemanticError::FunctionNotFound {
                name: format!("{}.{}", ident.name, field.name),
                pos: field.pos(),
            });
        };

        let member_kind = member_symbol.kind.clone();

        // Get the function ID from the symbol
        let func_id = match member_kind {
            SymbolKind::Function { func_id, .. } => func_id,
            SymbolKind::Type(_) => {
                let qualified_name = format!("{}.{}", ident.name, field.name);
                let ty = self.resolve_qualified_type_name(&qualified_name, call_line, call_col)?;
                if let Type::Struct(type_id) = ty {
                    let callee_expr = Expression::FieldAccess {
                        object: Box::new(Expression::Identifier(ident.clone())),
                        field: field.clone(),
                    };
                    let call = FunctionCall {
                        callee: Box::new(callee_expr),
                        arguments,
                    };
                    return Ok(Some(self.generate_struct_from_call(call, type_id)?));
                }

                return Err(SemanticError::TypeMismatch {
                    lhs: "Struct".to_string(),
                    rhs: ty.to_string(),
                    pos: SourcePos::at(call_line, call_col),
                });
            }
            _ => {
                return Err(SemanticError::FunctionNotFound {
                    name: format!("{}.{}", ident.name, field.name),
                    pos: field.pos(),
                });
            }
        };

        // Get the function definition from the imported module
        let imported_module = self.imported_modules.get(&module_path).ok_or_else(|| {
            SemanticError::Other(format!(
                "Module '{}' not found in imported modules",
                module_path
            ))
        })?;

        let function_def = imported_module
            .functions
            .get(func_id as usize)
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: format!("{}.{}", ident.name, field.name),
                pos: field.pos(),
            })?
            .clone();

        // A generic reached through a module path is instantiated in its
        // defining module. Without an explicit turbofish the type arguments are
        // inferred from the argument types, using the same narrow rule as the
        // same-module path (every parameter must name a type parameter).
        if !function_def.type_parameters.is_empty() {
            return self
                .generate_inferred_external_generic_call(
                    &module_path,
                    None,
                    field,
                    &function_def,
                    arguments,
                    call_line,
                    call_col,
                )
                .map(Some);
        }

        // Map the return type from the imported module's type table to the current
        // module's type table.  Without this, TypeIds in the return type (e.g. a
        // struct defined in the imported module) would refer to the wrong entries.
        let imported_module = self.imported_modules.get(&module_path).unwrap().clone();
        let mut type_map = std::collections::HashMap::new();
        let ret_type =
            self.map_type_from_module(&imported_module, &function_def.return_type, &mut type_map)?;

        // Process arguments
        let ordered_exprs = self.process_arguments(
            &format!("{}.{}", module_path, field.name),
            call_line,
            call_col,
            arguments,
            &function_def.param_names,
            &function_def.param_default_thunks,
            Some(&module_path),
        )?;

        let mut type_map = std::collections::HashMap::new();
        let mapped_params: Vec<Type> = function_def
            .params
            .iter()
            .map(|p| self.map_type_from_module(&imported_module, p, &mut type_map))
            .collect::<SaResult<Vec<_>>>()?;
        self.push_typed_argument_list(ordered_exprs, &mapped_params, call_line, call_col)?;

        // Check if this is an intrinsic function
        if let Some(intrinsic_name) = &function_def.intrinsic_name {
            // For intrinsic functions, use InvokeHost with the intrinsic name
            let string_id = self.add_string_constant(intrinsic_name);
            self.builder.call_host_function(string_id);
            self.normalize_retained_result(&ret_type);
        } else {
            // For non-intrinsic functions, emit CallExternal instruction
            // Store module path and function name in string constants for runtime resolution
            let module_path_idx = self.add_string_constant(&module_path);
            let symbol_name_idx = self.add_string_constant(&field.name);
            self.builder.call_external(module_path_idx, symbol_name_idx);
        }

        Ok(Some(ret_type))
    }

    /// Tries to generate a static method call or enum variant construction
    fn try_generate_static_call(
        &mut self,
        ident: &Identifier,
        field: &Identifier,
        callee_expr: Expression,
        arguments: CallArgs,
    ) -> SaResult<Option<Type>> {
        let Some(ty) = self.symbol_table.find_type_in_scope(&ident.name) else {
            return Ok(None);
        };

        match ty {
            Type::Struct(_) => {
                let result = self.generate_static_type_method_call(ident, field, arguments)?;
                Ok(Some(result))
            }
            Type::Enum(type_id) => {
                // Check if the field name is an enum variant; if so, construct the variant.
                // Otherwise, treat it as a static method call on the enum.
                if self.is_enum_variant(type_id, &field.name) {
                    let result =
                        self.generate_enum_variant_from_call(callee_expr, arguments, type_id)?;
                    Ok(Some(result))
                } else {
                    let result = self.generate_static_type_method_call(ident, field, arguments)?;
                    Ok(Some(result))
                }
            }
            _ => Ok(None),
        }
    }

    /// Returns true if `name` is a variant of the enum identified by `type_id`.
    fn is_enum_variant(&self, type_id: TypeId, name: &str) -> bool {
        if let TypeDefinition::Enum(e) = self.symbol_table.get_type(type_id) {
            e.variants.iter().any(|(vname, _)| vname.as_str() == name)
        } else {
            false
        }
    }

    /// Generates a static (non-instance) method call like `Type.method(...)`
    fn generate_static_type_method_call(
        &mut self,
        ident: &Identifier,
        field: &Identifier,
        arguments: CallArgs,
    ) -> SaResult<Type> {
        let struct_symbol_id = self.symbol_table.find_symbol_in_scope(&ident.name).ok_or(
            SemanticError::FunctionNotFound {
                name: format!("{}.{}", ident.name, field.name),
                pos: field.pos(),
            },
        )?;

        let struct_symbol = self.symbol_table.get_symbol(struct_symbol_id).unwrap();
        let method_symbol_id = struct_symbol.children.get(&field.name).cloned().ok_or(
            SemanticError::FunctionNotFound {
                name: format!("{}.{}", ident.name, field.name),
                pos: field.pos(),
            },
        )?;

        let method_symbol = self.symbol_table.get_symbol(method_symbol_id).unwrap();
        let func_id = match method_symbol.kind {
            SymbolKind::Function { func_id, .. } => func_id,
            _ => {
                return Err(SemanticError::FunctionNotFound {
                    name: format!("{}.{}", ident.name, field.name),
                    pos: field.pos(),
                });
            }
        };

        let function_def = self.symbol_table.get_function(func_id).clone();
        let ret_type = function_def.return_type.clone();

        if function_def.is_associated_value {
            return Err(SemanticError::Other(format!(
                "Associated value '{}.{}' is accessed without parentheses",
                ident.name, field.name
            )));
        }

        if Self::method_has_self_receiver(&function_def) {
            return Err(SemanticError::Other(format!(
                "Instance method '{}.{}' cannot be called as a static method",
                ident.name, field.name
            )));
        }

        let ordered_exprs = self.process_arguments(
            &format!("{}.{}", ident.name, field.name),
            field.line,
            field.col,
            arguments,
            &function_def.param_names,
            &function_def.param_default_thunks,
            None,
        )?;

        self.push_typed_argument_list(ordered_exprs, &function_def.params, field.line, field.col)?;
        self.builder.call(method_symbol_id);

        Ok(ret_type)
    }

    pub(in crate::bytecode::codegen) fn generate_associated_value_access(
        &mut self,
        type_id: TypeId,
        field: &Identifier,
    ) -> SaResult<Type> {
        if let Some(type_symbol_id) = self.symbol_table.find_symbol_for_type(type_id)
            && let Ok((method_symbol_id, function_def)) = self.resolve_method(type_symbol_id, field)
        {
            if !function_def.is_associated_value {
                return Err(SemanticError::Other(format!(
                    "Static method '{}' must be called with parentheses",
                    field.name
                )));
            }
            if !function_def.params.is_empty() {
                return Err(SemanticError::Other(format!(
                    "Associated value '{}' must not have parameters",
                    field.name
                )));
            }
            self.builder.call(method_symbol_id);
            return Ok(function_def.return_type);
        }

        let (module_path, type_name, function_def, mapped_return_type) =
            self.resolve_external_method(type_id, field)?;
        if !function_def.is_associated_value {
            return Err(SemanticError::Other(format!(
                "Static method '{}.{}' must be called with parentheses",
                type_name, field.name
            )));
        }
        if !function_def.params.is_empty() {
            return Err(SemanticError::Other(format!(
                "Associated value '{}.{}' must not have parameters",
                type_name, field.name
            )));
        }

        let module_path_idx = self.add_string_constant(&module_path);
        let qualified_method_name = format!("{}.{}", type_name, field.name);
        let method_name_idx = self.add_string_constant(&qualified_method_name);
        self.builder.call_external(module_path_idx, method_name_idx);
        Ok(mapped_return_type)
    }

    /// Generates an instance method call like `obj.method(...)`
    fn generate_instance_method_call(
        &mut self,
        object: &Box<Expression>,
        field: &Identifier,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        // Generate the object expression first (pushes receiver on stack)
        let object_ty = if (self.supports_fixed_place(object)
            || Self::contains_element_place(object))
            && matches!(
                self.infer_place_type(object),
                Some(Type::Struct(_) | Type::Enum(_))
            ) {
            self.generate_temporary_place_address(object.as_ref().clone(), false)?
        } else {
            self.generate_expression(object.as_ref().clone())?
        };

        // Try proto dispatch for box<Proto> or ref<Proto>
        if let Some(result) =
            self.try_generate_proto_method_call(&object_ty, field, arguments.clone())?
        {
            return Ok(result);
        }

        // Handle structural mutation of a value (non-boxed) array held in a
        // mutable place (e.g. `let mut xs = [..]; xs.push(v)`), before the
        // generic array-method path (which targets box-backed arrays).
        if let Some(result) = self.try_generate_value_array_mut_method(
            object.as_ref(),
            &object_ty,
            field,
            &arguments,
            call_line,
            call_col,
        )? {
            return Ok(result);
        }

        // Handle array method calls
        if let Some(result) =
            self.try_generate_array_method_call(&object_ty, field, &arguments, call_line, call_col)?
        {
            return Ok(result);
        }

        // Handle HashMap method calls
        if let Some(result) = self
            .try_generate_hashmap_method_call(&object_ty, field, &arguments, call_line, call_col)?
        {
            return Ok(result);
        }

        // Handle primitive method calls
        if let Some(result) = self.try_generate_primitive_method_call(
            &object_ty, field, &arguments, call_line, call_col,
        )? {
            return Ok(result);
        }

        // Regular struct instance method call
        self.generate_struct_instance_method_call(
            &object_ty,
            Some(object.as_ref()),
            field,
            arguments,
            call_line,
            call_col,
        )
    }

    /// Tries to generate a proto method call (dynamic dispatch)
    fn try_generate_proto_method_call(
        &mut self,
        object_ty: &Type,
        field: &Identifier,
        arguments: CallArgs,
    ) -> SaResult<Option<Type>> {
        // Extract (base proto id, optional type args) from the receiver type.
        // Accepts ref<P> / box<P> / handle<P> for plain protos, ref<P<...>> /
        // box<P<...>> / handle<P<...>> for generic protos. `handle<P>` reuses
        // the box/ref proto-dispatch pathway: at runtime a persistent foreign
        // handle is the same `Data::ProtoBoxRef` representation as `box<F>`
        // (see `Context::alloc_foreign_handle`), so `CallProtoMethod` dispatch
        // works unchanged.
        let (proto_id, proto_args): (Option<u32>, Vec<Type>) = match object_ty {
            Type::BoxType(inner)
            | Type::Reference(inner)
            | Type::RefMut(inner)
            | Type::RetainedReference(inner)
            | Type::HandleType(inner) => match inner.as_ref() {
                Type::Proto(id) => (Some(*id), Vec::new()),
                Type::ProtoGeneric { base, args } => (Some(*base), args.clone()),
                _ => (None, Vec::new()),
            },
            _ => (None, Vec::new()),
        };

        let Some(proto_id) = proto_id else {
            return Ok(None);
        };

        let result =
            self.generate_proto_dispatch(proto_id, &proto_args, object_ty, field, arguments)?;
        Ok(Some(result))
    }

    /// Generates dynamic dispatch for a proto method call.
    ///
    /// When `proto_args` is non-empty the proto is generic and its method
    /// templates are substituted with the args at this call site to produce
    /// the expected param/return types. Non-generic proto dispatch uses the
    /// eagerly-resolved `proto.methods` as before.
    fn generate_proto_dispatch(
        &mut self,
        proto_id: u32,
        proto_args: &[Type],
        object_ty: &Type,
        field: &Identifier,
        arguments: CallArgs,
    ) -> SaResult<Type> {
        // Pull either the resolved signature directly (non-generic) or the
        // substituted form (generic).
        let (method_params, method_return): (Vec<Type>, Option<Type>) = {
            let proto = match &self.symbol_table.types[proto_id as usize] {
                TypeDefinition::Proto(p) => p,
                _ => return Err(SemanticError::Other("Expected proto type".to_string())),
            };

            if proto.type_parameters.is_empty() {
                proto
                    .methods
                    .iter()
                    .find(|(name, _, _)| name == &field.name)
                    .map(|(_, params, ret)| (params.clone(), ret.clone()))
                    .ok_or_else(|| SemanticError::FunctionNotFound {
                        name: format!("proto method {}", field.name),
                        pos: field.pos(),
                    })?
            } else {
                let templates = proto.method_templates.clone();
                let type_params = proto.type_parameters.clone();
                let proto_qualified_for_self = proto.qualified_name.clone();

                if proto_args.len() != type_params.len() {
                    return Err(SemanticError::Other(format!(
                        "proto method '{}' invoked with {} type arg(s), expected {}",
                        field.name,
                        proto_args.len(),
                        type_params.len()
                    )));
                }

                let mut substitution: std::collections::HashMap<
                    crate::intern::InternedString,
                    crate::ast::Type,
                > = type_params
                    .iter()
                    .zip(proto_args.iter())
                    .map(|(name, arg)| (name.clone(), self.type_to_parsed_type(arg)))
                    .collect();
                substitution.insert(
                    crate::intern::InternedString::from("Self"),
                    crate::ast::Type::Identifier(crate::ast::Identifier {
                        name: proto_qualified_for_self,
                        line: 0,
                        col: 0,
                    }),
                );

                let (mname_match, params_t, return_t) = templates
                    .iter()
                    .find(|(name, _, _)| name == &field.name)
                    .ok_or_else(|| SemanticError::FunctionNotFound {
                        name: format!("proto method {}", field.name),
                        pos: field.pos(),
                    })?
                    .clone();
                let _ = mname_match;

                let mut params = Vec::with_capacity(params_t.len());
                for p in &params_t {
                    let sub = self.substitute_parsed_type(p, &substitution);
                    params.push(self.get_semantic_type(&sub)?);
                }
                let ret = match return_t {
                    Some(ref r) => {
                        let sub = self.substitute_parsed_type(r, &substitution);
                        Some(self.get_semantic_type(&sub)?)
                    }
                    None => None,
                };
                (params, ret)
            }
        };

        // Receiver-kind compatibility check. The proto method's first param
        // wraps `Type::Proto(proto_id)` (or a substituted form that still
        // references the base proto via Self). Compare base proto ids.
        let receiver_inner_accepts_object = |inner: &Type| -> bool {
            match inner {
                Type::Proto(receiver_proto) => self.proto_is_subtype(proto_id, *receiver_proto),
                Type::ProtoGeneric { base, .. } => self.proto_is_subtype(proto_id, *base),
                _ => false,
            }
        };
        if let Some(receiver_ty) = method_params.first() {
            let object_is_box = matches!(object_ty, Type::BoxType(_));
            let object_is_ref = matches!(object_ty, Type::Reference(_));
            let object_is_refmut =
                matches!(object_ty, Type::RefMut(_) | Type::RetainedReference(_));
            // `handle<F>` is a persistent, non-owning, read-only identity
            // (never mutable, never `box`-owning), so it auto-borrows into
            // `ref self` methods only — the same as a plain `ref<F>` caller.
            let object_is_handle = matches!(object_ty, Type::HandleType(_));
            let allowed = match receiver_ty {
                // `ref self` (read): box / ref / refmut / handle callers all auto-borrow.
                Type::Reference(inner) if receiver_inner_accepts_object(inner) => {
                    object_is_box || object_is_ref || object_is_refmut || object_is_handle
                }
                // `refmut self` (write): box / refmut callers only — not a read-only `ref`.
                Type::RefMut(inner) if receiver_inner_accepts_object(inner) => {
                    object_is_box || object_is_refmut
                }
                Type::BoxType(inner) if receiver_inner_accepts_object(inner) => object_is_box,
                _ => true,
            };
            if !allowed {
                return Err(SemanticError::TypeMismatch {
                    lhs: format!(
                        "proto method '{}' receiver {}",
                        field.name,
                        self.type_to_string(receiver_ty)
                    ),
                    rhs: format!("caller expression {}", self.type_to_string(object_ty)),
                    pos: SourcePos::at(field.line, field.col),
                });
            }
        }

        let expected_params = method_params.get(1..).unwrap_or(&[]);
        let ordered_exprs = self.process_positional_arguments(
            &format!("proto method {}", field.name),
            field.line,
            field.col,
            arguments,
            expected_params.len(),
        )?;
        self.push_typed_argument_list(ordered_exprs, expected_params, field.line, field.col)?;

        // Hash the method name. Runtime dispatch (`CallProtoMethod`) is keyed
        // by (proto base id, method-name hash), independent of type args.
        let mut hasher = DefaultHasher::new();
        field.name.hash(&mut hasher);
        let method_hash = hasher.finish() as u32;

        self.builder
            .add_instruction(Instruction::CallProtoMethod(proto_id, method_hash));

        let return_type = method_return.unwrap_or(Type::Primitive(PrimitiveType::Unit));
        self.normalize_retained_result(&return_type);
        Ok(return_type)
    }

    /// Tries to handle primitive method calls (e.g., string methods)
    fn try_generate_primitive_method_call(
        &mut self,
        object_ty: &Type,
        field: &Identifier,
        arguments: &CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Option<Type>> {
        let prim_ty = match object_ty {
            Type::Primitive(p) => Some(p),
            Type::BoxType(inner) => match inner.as_ref() {
                Type::Primitive(p) => Some(p),
                _ => None,
            },
            Type::Reference(inner) | Type::RefMut(inner) | Type::RetainedReference(inner) => {
                match inner.as_ref() {
                    Type::Primitive(p) => Some(p),
                    _ => None,
                }
            }
            _ => None,
        };

        if let Some(prim_ty) = prim_ty {
            if matches!(
                object_ty,
                Type::Reference(_) | Type::RefMut(_) | Type::RetainedReference(_)
            ) {
                self.builder.view_load();
            }
            let result =
                self.handle_primitive_method_call(prim_ty, field, arguments, call_line, call_col)?;
            return Ok(Some(result));
        }

        Ok(None)
    }

    /// Structural mutation of a value (non-boxed) array via copy-on-write with
    /// store-back to its local slot. Handles `push`/`pop`/`insert`/`remove`/
    /// `clear` on a `let mut` local array. Returns `Ok(None)` for non-value-array
    /// receivers or non-mutating methods (which fall through to the generic path).
    fn try_generate_value_array_mut_method(
        &mut self,
        object_expr: &Expression,
        object_ty: &Type,
        field: &Identifier,
        arguments: &CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Option<Type>> {
        let Type::Array(elem) = object_ty else {
            return Ok(None);
        };
        let elem = elem.as_ref().clone();
        let unit = Type::Primitive(PrimitiveType::Unit);
        let int = Type::Primitive(PrimitiveType::Int);

        let spec: Option<(&str, Vec<Type>, Type)> = match field.name.as_str() {
            "push" => Some(("array.push_value", vec![elem.clone()], unit.clone())),
            "extend" => Some((
                "array.extend_value",
                vec![Type::Array(Box::new(elem.clone()))],
                unit.clone(),
            )),
            "clear" => Some(("array.clear_value", vec![], unit.clone())),
            "insert" => Some((
                "array.insert_value",
                vec![int.clone(), elem.clone()],
                unit.clone(),
            )),
            "pop" => Some((
                "array.pop_value",
                vec![],
                Type::Nullable(Box::new(elem.clone())),
            )),
            "remove" => Some((
                "array.remove_value",
                vec![int.clone()],
                Type::Nullable(Box::new(elem.clone())),
            )),
            _ => None,
        };
        let Some((intrinsic, expected_args, ret_ty)) = spec else {
            return Ok(None);
        };

        if !self.is_mutable_place(object_expr) {
            return Err(SemanticError::Other(format!(
                "Cannot call mutating method '{}' on '{}': it is not a mutable place (use a `let mut` array or a `box<array<T>>`)",
                field.name,
                object_expr.get_name()
            )));
        }
        let var_id = match object_expr {
            Expression::Identifier(id) => self
                .local_scope
                .as_ref()
                .and_then(|s| s.find_variable(&id.name)),
            _ => None,
        };
        let Some(var_id) = var_id else {
            return Err(SemanticError::Other(format!(
                "Structural mutation of the value array '{}' is only supported when it is a `let mut` local; use `box<array<T>>` for nested or handle-rooted arrays",
                object_expr.get_name()
            )));
        };

        if intrinsic == "array.extend_value"
            && let [(None, Expression::ArrayLiteral { elements, .. })] = arguments.as_slice()
        {
            for element in elements {
                let got =
                    self.generate_expression_with_expected_type(element.clone(), Some(&elem))?;
                if !self.types_compatible(&got, &elem) {
                    return Err(SemanticError::TypeMismatch {
                        lhs: self.type_to_string(&elem),
                        rhs: self.type_to_string(&got),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
            }
            self.builder.call_intrinsic_n(
                crate::bytecode::IntrinsicId::ArrayExtendLiteralValue,
                elements.len() as u32,
            );
            self.builder.stvar(var_id);
            return Ok(Some(ret_ty));
        }

        // Receiver array is already on the stack; push positional arguments.
        let ordered = self.process_positional_arguments(
            &format!("array.{}", field.name),
            call_line,
            call_col,
            arguments.clone(),
            expected_args.len(),
        )?;
        self.push_typed_argument_list(ordered, &expected_args, call_line, call_col)?;

        if let Some(intrinsic) = crate::bytecode::IntrinsicId::from_name(intrinsic) {
            self.builder.call_intrinsic(intrinsic);
        } else {
            let sid = self.add_string_constant(intrinsic);
            self.builder.call_host_function(sid);
        }
        // The value intrinsic leaves the modified array on top of the stack;
        // store it back into the local slot. Any method result sits below it.
        self.builder.stvar(var_id);

        Ok(Some(ret_ty))
    }

    /// Tries to handle array method calls (e.g., arr.len(), arr.slice())
    fn try_generate_array_method_call(
        &mut self,
        object_ty: &Type,
        field: &Identifier,
        arguments: &CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Option<Type>> {
        // Check if the type is an array (possibly wrapped in ref or box)
        let is_array_ty = match object_ty {
            Type::Array(_) => true,
            Type::BoxType(inner) => matches!(inner.as_ref(), Type::Array(_)),
            Type::Reference(inner) | Type::RefMut(inner) | Type::RetainedReference(inner) => {
                matches!(inner.as_ref(), Type::Array(_))
            }
            _ => false,
        };

        if !is_array_ty {
            return Ok(None);
        }

        // Delegate to helper function
        let result =
            self.handle_array_method_call(object_ty, field, arguments, call_line, call_col)?;
        Ok(Some(result))
    }

    /// Tries to generate a HashMap method call if the object is a Map type
    fn try_generate_hashmap_method_call(
        &mut self,
        object_ty: &Type,
        field: &Identifier,
        arguments: &Vec<(Option<Identifier>, Expression)>,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Option<Type>> {
        // Extract key and value types from the Map type (possibly wrapped in ref or box)
        let (key_type, val_type) = match object_ty {
            Type::Map(k, v) => (k.as_ref().clone(), v.as_ref().clone()),
            Type::BoxType(inner) => match inner.as_ref() {
                Type::Map(k, v) => (k.as_ref().clone(), v.as_ref().clone()),
                _ => return Ok(None),
            },
            Type::Reference(inner) | Type::RefMut(inner) | Type::RetainedReference(inner) => {
                match inner.as_ref() {
                    Type::Map(k, v) => (k.as_ref().clone(), v.as_ref().clone()),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        };

        let result = self.handle_hashmap_method_call(
            &key_type, &val_type, object_ty, field, arguments, call_line, call_col,
        )?;
        Ok(Some(result))
    }

    /// Generates a struct instance method call
    fn generate_struct_instance_method_call(
        &mut self,
        object_ty: &Type,
        object_expr: Option<&Expression>,
        field: &Identifier,
        arguments: CallArgs,
        _call_line: usize,
        _call_col: usize,
    ) -> SaResult<Type> {
        // Extract the type_id for source_module lookup (works for both struct and enum)
        let type_id_opt = match object_ty {
            Type::Reference(inner)
            | Type::RefMut(inner)
            | Type::BoxType(inner)
            | Type::RetainedReference(inner) => match inner.as_ref() {
                Type::Struct(id) | Type::Enum(id) => Some(*id),
                _ => None,
            },
            Type::Struct(id) | Type::Enum(id) => Some(*id),
            _ => None,
        };

        let type_symbol_id = type_id_opt.and_then(|id| self.symbol_table.find_symbol_for_type(id));

        // Try local method resolution first
        let mut owner_symbol_id = type_symbol_id;
        let mut local_result =
            type_symbol_id.and_then(|sym_id| self.resolve_method(sym_id, field).ok());

        // A monomorphized generic type has a type-table entry but no symbol, so
        // its methods live on the *base* declaration's symbol. Resolve there and
        // monomorphize the method at the receiver's type arguments.
        if local_result.is_none()
            && let Some(type_id) = type_id_opt
            && let Some((base_symbol_id, resolved)) =
                self.resolve_monomorphized_method(type_id, field, &[], &arguments)?
        {
            owner_symbol_id = Some(base_symbol_id);
            local_result = Some(resolved);
        }

        if let Some((method_symbol_id, function_def)) = local_result {
            if !Self::method_has_self_receiver(&function_def) {
                return Err(SemanticError::Other(format!(
                    "Static method '{}' cannot be called as an instance method",
                    field.name
                )));
            }
            self.validate_receiver_type(
                object_ty,
                &function_def,
                &field.name,
                field.line,
                field.col,
            )?;

            // `refmut self` auto-borrowing from a value receiver requires that
            // receiver to be a mutable place, so `let s = S(); s.mutate()` is
            // rejected while `let mut s = S(); s.mutate()` is allowed. Handle
            // receivers (`box`/`refmut`) carry their own mutability.
            if matches!(function_def.params.first(), Some(Type::RefMut(_)))
                && !matches!(
                    object_ty,
                    Type::BoxType(_) | Type::RefMut(_) | Type::RetainedReference(_)
                )
                && let Some(obj) = object_expr
                && !self.is_mutable_place(obj)
            {
                return Err(SemanticError::Other(format!(
                    "Cannot call `refmut self` method '{}' on '{}': the receiver is not a mutable place (use a `let mut` binding, a `box<T>`, or a `refmut<T>`)",
                    field.name,
                    obj.get_name()
                )));
            }
            let param_names_full = &function_def.param_names;
            if matches!(
                function_def.params.first(),
                Some(Type::Struct(_) | Type::Enum(_))
            ) && let Some(object) = object_expr
            {
                self.check_exposed_move(object, &function_def.params[0])?;
            }
            self.adapt_method_receiver(object_ty, &function_def.params[0]);
            let param_default_thunks = function_def.default_thunks_skipping(1);

            let type_symbol = self
                .symbol_table
                .get_symbol(owner_symbol_id.unwrap())
                .unwrap();

            let ordered_exprs = self.process_arguments(
                &format!("{}.{}", type_symbol.name, field.name),
                field.line,
                field.col,
                arguments,
                &param_names_full[1..],
                &param_default_thunks,
                None,
            )?;

            self.push_typed_argument_list(
                ordered_exprs,
                &function_def.params[1..],
                field.line,
                field.col,
            )?;
            self.builder.call(method_symbol_id);

            return Ok(function_def.return_type.clone());
        }

        // Callable-field fallback (gaps.md #6): `recv.field(args)` where no
        // method named `field` exists but the struct has a *field* of that name
        // holding a callable — a `fn(...)` closure or a single-method
        // `box<P>`/`ref<P>` (e.g. `box<crosscom.IAction>`). The receiver is
        // already on the stack; load the field from it and invoke it directly,
        // so an explicit `let cb = self.field; cb()` is no longer required.
        if let Some(type_id) = type_id_opt
            && let Some(result) =
                self.try_generate_callable_field_call(type_id, field, &arguments)?
        {
            return Ok(result);
        }

        // Fallback: look for the method in the source module (cross-module method call)
        let type_id = type_id_opt.ok_or_else(|| SemanticError::FunctionNotFound {
            name: field.name.to_string(),
            pos: field.pos(),
        })?;

        let (source_module_path, type_name, function_def, mapped_return_type) =
            self.resolve_external_method(type_id, field)?;

        // Process arguments using the imported function definition
        let param_names_full = &function_def.param_names;
        let param_default_thunks = function_def.default_thunks_skipping(1);

        if !Self::method_has_self_receiver(&function_def) {
            return Err(SemanticError::Other(format!(
                "Static method '{}.{}' cannot be called as an instance method",
                type_name, field.name
            )));
        }

        // Map parameter types from source module
        let imported_module = self
            .imported_modules
            .get(&source_module_path)
            .unwrap()
            .clone();
        let mut type_map = std::collections::HashMap::new();
        let mapped_params_full: Vec<Type> = function_def
            .params
            .iter()
            .map(|p| self.map_type_from_module(&imported_module, p, &mut type_map))
            .collect::<SaResult<Vec<_>>>()?;

        self.validate_receiver_type(
            object_ty,
            &crate::semantic::Function {
                params: mapped_params_full.clone(),
                ..function_def.clone()
            },
            &field.name,
            field.line,
            field.col,
        )?;

        if matches!(
            mapped_params_full.first(),
            Some(Type::Struct(_) | Type::Enum(_))
        ) && let Some(object) = object_expr
        {
            self.check_exposed_move(object, &mapped_params_full[0])?;
        }
        self.adapt_method_receiver(object_ty, &mapped_params_full[0]);

        let ordered_exprs = self.process_arguments(
            &format!("{}.{}", type_name, field.name),
            field.line,
            field.col,
            arguments,
            &param_names_full[1..],
            &param_default_thunks,
            Some(&source_module_path),
        )?;

        self.push_typed_argument_list(
            ordered_exprs,
            &mapped_params_full[1..],
            field.line,
            field.col,
        )?;

        // Emit CallExternal for cross-module method call
        let module_path_idx = self.add_string_constant(&source_module_path);
        // Use qualified method name: "TypeName.method_name"
        let method_qualified_name = format!("{}.{}", type_name, field.name);
        let symbol_name_idx = self.add_string_constant(&method_qualified_name);
        self.builder.call_external(module_path_idx, symbol_name_idx);

        Ok(mapped_return_type)
    }

    /// Tries to lower `recv.field(args)` to a call on a callable *field* named
    /// `field` (rather than a method). Supports `fn(...)`-typed fields (emits a
    /// field-load + `CallClosure`) and single-method `box<P>`/`ref<P>` fields
    /// such as `box<crosscom.IAction>` (emits a field-load + proto dispatch on
    /// the proto's sole method). Returns `Ok(None)` when no such field exists or
    /// the field isn't callable, so the caller can continue its normal
    /// resolution. Assumes the receiver is already on the stack; the field-load
    /// consumes it and leaves the callable value in its place.
    fn try_generate_callable_field_call(
        &mut self,
        type_id: u32,
        field: &Identifier,
        arguments: &CallArgs,
    ) -> SaResult<Option<Type>> {
        // Locate a field (not a method) named `field.name`, capturing its index,
        // type, and whether visibility allows access from here.
        let field_info = {
            let TypeDefinition::Struct(struct_def) = self.symbol_table.get_type(type_id) else {
                return Ok(None);
            };
            let Some((idx, (_n, fty))) = struct_def
                .fields
                .iter()
                .enumerate()
                .find(|(_i, (fname, _))| fname == &field.name)
                .map(|(idx, (n, fty))| (idx, (n.clone(), fty.clone())))
            else {
                return Ok(None);
            };
            self.ensure_struct_field_visible(struct_def, idx, &field.name, field.line, field.col)?;
            (idx, fty)
        };
        let (field_idx, field_ty) = field_info;

        match &field_ty {
            // Closure field: load it and CallClosure with the supplied args.
            Type::Function {
                params,
                return_type,
            } => {
                let params = params.clone();
                let return_type = (**return_type).clone();
                self.builder.ldfield(field_idx as u32);
                let ordered = self.process_positional_arguments(
                    field.name.as_str(),
                    field.line,
                    field.col,
                    arguments.clone(),
                    params.len(),
                )?;
                self.push_typed_argument_list(ordered, &params, field.line, field.col)?;
                self.builder.call_closure(params.len() as u32);
                Ok(Some(return_type))
            }
            // Single-method proto field (e.g. `box<IAction>` or a persistent
            // `handle<IAction>`): load it and dispatch the proto's sole
            // method.
            Type::BoxType(inner)
            | Type::Reference(inner)
            | Type::RefMut(inner)
            | Type::RetainedReference(inner)
            | Type::HandleType(inner) => {
                let Type::Proto(proto_id) = inner.as_ref() else {
                    return Ok(None);
                };
                let proto_id = *proto_id;
                let method_name = {
                    let TypeDefinition::Proto(proto) = &self.symbol_table.types[proto_id as usize]
                    else {
                        return Ok(None);
                    };
                    if proto.methods.len() != 1 {
                        return Ok(None);
                    }
                    proto.methods[0].0.clone()
                };
                self.builder.ldfield(field_idx as u32);
                let method_ident = Identifier {
                    name: method_name,
                    line: field.line,
                    col: field.col,
                };
                let result = self.generate_proto_dispatch(
                    proto_id,
                    &[],
                    &field_ty,
                    &method_ident,
                    arguments.clone(),
                )?;
                Ok(Some(result))
            }
            _ => Ok(None),
        }
    }

    /// Resolves a method from an imported module by looking up the type's source_module.
    /// Returns (module_path, type_name, function_def, mapped_return_type).
    fn resolve_external_method(
        &mut self,
        type_id: u32,
        field: &Identifier,
    ) -> SaResult<(InternedString, String, crate::semantic::Function, Type)> {
        let type_def = self
            .symbol_table
            .types
            .get(type_id as usize)
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            })?;

        let (source_module, type_name) = match type_def {
            TypeDefinition::Struct(s) => {
                let name = s
                    .qualified_name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&s.qualified_name)
                    .to_string();
                (s.source_module.clone(), name)
            }
            TypeDefinition::Enum(e) => {
                let name = e
                    .qualified_name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&e.qualified_name)
                    .to_string();
                (e.source_module.clone(), name)
            }
            _ => (None, String::new()),
        };

        let module_path = source_module.ok_or_else(|| SemanticError::FunctionNotFound {
            name: field.name.to_string(),
            pos: field.pos(),
        })?;

        let module = self
            .imported_modules
            .get(&module_path)
            .cloned()
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            })?;

        // Find the type symbol in the source module
        let root = module
            .symbols
            .first()
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            })?;

        let type_sym_id = root.children.get(type_name.as_str()).ok_or_else(|| {
            SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            }
        })?;

        let type_sym = module.symbols.get(*type_sym_id as usize).ok_or_else(|| {
            SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            }
        })?;

        // Find the method in the type's children
        let method_sym_id =
            type_sym
                .children
                .get(&field.name)
                .ok_or_else(|| SemanticError::FunctionNotFound {
                    name: field.name.to_string(),
                    pos: field.pos(),
                })?;

        let method_sym = module.symbols.get(*method_sym_id as usize).ok_or_else(|| {
            SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            }
        })?;

        let func_id = match method_sym.kind {
            SymbolKind::Function { func_id, .. } => func_id,
            _ => {
                return Err(SemanticError::FunctionNotFound {
                    name: field.name.to_string(),
                    pos: field.pos(),
                });
            }
        };

        let function_def = module
            .functions
            .get(func_id as usize)
            .ok_or_else(|| SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            })?
            .clone();

        if !function_def.is_pub {
            return Err(SemanticError::Other(format!(
                "Method '{}.{}' is private to module '{}'",
                type_name, field.name, module_path
            )));
        }

        // Map the return type from the imported module's type table to the current module's
        let mut type_map = std::collections::HashMap::new();
        let mapped_return_type =
            self.map_type_from_module(&module, &function_def.return_type, &mut type_map)?;

        Ok((module_path, type_name, function_def, mapped_return_type))
    }

    /// Resolves a method symbol and its function definition (local only)
    /// The `(base type id, type arguments)` a monomorphized struct/enum came
    /// from. Monomorphization records a *type* but no symbol, and methods live
    /// in a symbol's `children` map, so method lookup has to be redirected to
    /// the base declaration.
    fn monomorphization_origin(&self, type_id: TypeId) -> Option<(TypeId, Vec<Type>)> {
        match self.symbol_table.get_type(type_id) {
            TypeDefinition::Struct(s) => s.monomorphization.clone(),
            TypeDefinition::Enum(e) => e.monomorphization.clone(),
            TypeDefinition::Proto(_) => None,
        }
    }

    /// Resolve `field` as a method of the monomorphized type `type_id`,
    /// monomorphizing it at the receiver's type arguments.
    ///
    /// `extra_type_args` are the method's *own* type arguments, appended after
    /// the type's: a method declared inside a generic type stores
    /// `type_parameters` as `enclosing ++ own`, so the two lists concatenate in
    /// that order.
    ///
    /// Returns the base type's symbol id (for diagnostics) together with the
    /// monomorphized method's symbol and signature, or `None` when `type_id` is
    /// not a monomorphization or declares no such method.
    fn resolve_monomorphized_method(
        &mut self,
        type_id: TypeId,
        field: &Identifier,
        extra_type_args: &[Type],
        arguments: &[(Option<Identifier>, Expression)],
    ) -> SaResult<Option<(SymbolId, (SymbolId, crate::semantic::Function))>> {
        let Some((base_type_id, mut type_args)) = self.monomorphization_origin(type_id) else {
            return Ok(None);
        };
        let Some(base_symbol_id) = self.symbol_table.find_symbol_for_type(base_type_id) else {
            return Ok(None);
        };
        let Ok((_, base_func)) = self.resolve_method(base_symbol_id, field) else {
            return Ok(None);
        };
        let Some(base_func_id) = self
            .symbol_table
            .get_symbol(base_symbol_id)
            .and_then(|s| s.children.get(&field.name).copied())
            .and_then(|id| self.symbol_table.get_symbol(id))
            .and_then(|s| s.get_func_id())
        else {
            return Ok(None);
        };

        if extra_type_args.is_empty() && base_func.type_parameters.len() > type_args.len() {
            type_args.extend(self.infer_method_own_type_args(
                &base_func,
                type_args.len(),
                arguments,
                field,
            )?);
        } else {
            type_args.extend_from_slice(extra_type_args);
        }

        let self_type = self.self_type_for(type_id);
        let (_addr, mono_func_id, symbol_id) = self.monomorphize_function_with_self(
            base_func_id,
            type_args,
            Some(self_type),
            &field.name,
            field.line,
            field.col,
        )?;
        let mono = self.symbol_table.get_function(mono_func_id).clone();
        Ok(Some((base_symbol_id, (symbol_id, mono))))
    }

    /// Infer a method's *own* type arguments (those after the enclosing type's)
    /// from the call's arguments, when no turbofish was written.
    ///
    /// Deliberately narrow, matching `generate_inferred_generic_call`: a
    /// parameter must name one of the method's own type parameters directly,
    /// and the argument's type must be statically evident without generating
    /// code — the receiver is already on the stack at this point, so arguments
    /// cannot be emitted early just to observe their types. Anything else asks
    /// for an explicit turbofish.
    fn infer_method_own_type_args(
        &self,
        base_func: &crate::semantic::Function,
        enclosing_count: usize,
        arguments: &[(Option<Identifier>, Expression)],
        field: &Identifier,
    ) -> SaResult<Vec<Type>> {
        let own: Vec<InternedString> = base_func.type_parameters[enclosing_count..].to_vec();
        let turbofish_hint =
            || Self::explicit_type_args_required(&field.name.to_string(), field.line, field.col);

        let Some(parsed_params) = base_func.generic_param_types.as_ref() else {
            return Err(turbofish_hint());
        };
        // Skip the receiver, then pair positionally with the call's arguments.
        let value_params = &parsed_params[1..];
        if arguments.len() != value_params.len() || arguments.iter().any(|(name, _)| name.is_some())
        {
            return Err(turbofish_hint());
        }

        let mut bindings: std::collections::HashMap<InternedString, Type> =
            std::collections::HashMap::new();
        for (parsed, (_, arg)) in value_params.iter().zip(arguments.iter()) {
            let crate::ast::Type::Identifier(ident) = parsed else {
                continue;
            };
            if !own.contains(&ident.name) {
                continue;
            }
            let Some(arg_ty) = self.static_expression_type(arg) else {
                return Err(turbofish_hint());
            };
            match bindings.get(&ident.name) {
                Some(bound) if *bound != arg_ty => {
                    return Err(SemanticError::TypeMismatch {
                        lhs: format!(
                            "type parameter '{}' of '{}' already inferred as {}",
                            ident.name,
                            field.name,
                            self.type_to_string(bound)
                        ),
                        rhs: format!("argument of type {}", self.type_to_string(&arg_ty)),
                        pos: SourcePos::at(field.line, field.col),
                    });
                }
                _ => {
                    bindings.insert(ident.name.clone(), arg_ty);
                }
            }
        }

        own.iter()
            .map(|name| bindings.get(name).cloned().ok_or_else(turbofish_hint))
            .collect()
    }

    /// The type of an expression that can be determined without generating any
    /// code: a literal or a place (local, field, index).
    fn static_expression_type(&self, expr: &Expression) -> Option<Type> {
        match expr {
            Expression::IntegerLiteral(_) => Some(Type::Primitive(PrimitiveType::Int)),
            Expression::FloatLiteral(_) => Some(Type::Primitive(PrimitiveType::Float)),
            Expression::BooleanLiteral(_) => Some(Type::Primitive(PrimitiveType::Bool)),
            Expression::StringLiteral(_) | Expression::InterpolatedString { .. } => {
                Some(Type::Primitive(PrimitiveType::String))
            }
            other => self.infer_place_type(other),
        }
    }

    /// `Self` for a method monomorphized against `type_id`.
    fn self_type_for(&self, type_id: TypeId) -> Type {
        match self.symbol_table.get_type(type_id) {
            TypeDefinition::Enum(_) => Type::Enum(type_id),
            _ => Type::Struct(type_id),
        }
    }

    fn resolve_method(
        &self,
        type_symbol_id: SymbolId,
        field: &Identifier,
    ) -> SaResult<(SymbolId, crate::semantic::Function)> {
        let type_symbol = self.symbol_table.get_symbol(type_symbol_id).unwrap();
        let method_symbol_id = type_symbol.children.get(&field.name).cloned().ok_or(
            SemanticError::FunctionNotFound {
                name: field.name.to_string(),
                pos: field.pos(),
            },
        )?;

        let method_symbol = self.symbol_table.get_symbol(method_symbol_id).unwrap();
        let method_func_id = match method_symbol.kind {
            SymbolKind::Function { func_id, .. } => func_id,
            _ => {
                return Err(SemanticError::FunctionNotFound {
                    name: field.name.to_string(),
                    pos: field.pos(),
                });
            }
        };

        let function_def = self.symbol_table.get_function(method_func_id).clone();
        Ok((method_symbol_id, function_def))
    }

    /// Handles simple calls: top-level functions, constructors, and intrinsics
    fn generate_simple_call(
        &mut self,
        call_name: String,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        // Check if the callee is a local variable of function type (closure call)
        if let Some(scope) = &self.local_scope {
            if let Some(var_id) = scope.find_variable(&call_name) {
                let var_type = scope.get_variable_type(var_id).clone();
                if let Type::Function {
                    params,
                    return_type,
                } = var_type
                {
                    // Load the closure value first (it sits below the arguments on the stack)
                    self.builder.ldvar(var_id);
                    let ordered_exprs = self.process_positional_arguments(
                        &call_name,
                        call_line,
                        call_col,
                        arguments,
                        params.len(),
                    )?;
                    self.push_typed_argument_list(ordered_exprs, &params, call_line, call_col)?;
                    let arg_count = params.len() as u32;
                    // Call it
                    self.builder.call_closure(arg_count);
                    return Ok(*return_type);
                }
            }
            if let Some(param_id) = scope.find_param(&call_name) {
                let param_type = scope.get_param_type(param_id).clone();
                if let Type::Function {
                    params,
                    return_type,
                } = param_type
                {
                    self.builder.ldpar(param_id);
                    let ordered_exprs = self.process_positional_arguments(
                        &call_name,
                        call_line,
                        call_col,
                        arguments,
                        params.len(),
                    )?;
                    self.push_typed_argument_list(ordered_exprs, &params, call_line, call_col)?;
                    let arg_count = params.len() as u32;
                    self.builder.call_closure(arg_count);
                    return Ok(*return_type);
                }
            }
        }

        // Handle box(expr) intrinsic
        if call_name == "box" {
            return self.generate_box_intrinsic(arguments, call_line, call_col);
        }

        // Handle Self(...) constructor
        if call_name == "Self" {
            return self.generate_self_constructor(arguments, call_line, call_col);
        }

        // Try struct constructor by type name
        if let Some(ty) = self.symbol_table.find_type_in_scope(&call_name)
            && let Type::Struct(type_id) = ty
        {
            return self.generate_struct_from_call(
                FunctionCall {
                    callee: Box::new(Expression::Identifier(Identifier {
                        name: call_name.clone().into(),
                        line: call_line,
                        col: call_col,
                    })),
                    arguments,
                },
                type_id,
            );
        }

        // Try function call
        self.generate_regular_function_call(call_name, arguments, call_line, call_col)
    }

    /// Generates the box(expr) intrinsic
    fn generate_box_intrinsic(
        &mut self,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        if arguments.len() != 1 {
            return Err(SemanticError::Other(format!(
                "box() requires exactly one argument, found {} at line {} column {}",
                arguments.len(),
                call_line,
                call_col
            )));
        }

        let (name_opt, expr) = &arguments[0];
        if name_opt.is_some() {
            return Err(SemanticError::Other(format!(
                "box() does not accept named arguments at line {} column {}",
                call_line, call_col
            )));
        }

        let inner_ty = self.generate_expression_with_expected_type(expr.clone(), None)?;
        if self.type_contains_ref(&inner_ty) {
            return Err(SemanticError::Other(
                "Cannot store a non-escapable borrowed view in box".into(),
            ));
        }
        self.builder.box_alloc();
        Ok(Type::BoxType(Box::new(inner_ty)))
    }

    /// Generates Self(...) constructor for structs
    fn generate_self_constructor(
        &mut self,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let Some(self_type) = &self.current_self_type else {
            return Err(SemanticError::Other(format!(
                "Self can only be used inside methods at line {} column {}",
                call_line, call_col
            )));
        };

        match self_type {
            Type::Struct(type_id) => self.generate_struct_from_call(
                FunctionCall {
                    callee: Box::new(Expression::Identifier(Identifier {
                        name: "Self".into(),
                        line: call_line,
                        col: call_col,
                    })),
                    arguments,
                },
                *type_id,
            ),
            Type::Enum(_) => Err(SemanticError::Other(format!(
                "Self(...) constructor is not valid for enums. Use Self.VariantName(...) at line {} column {}",
                call_line, call_col
            ))),
            _ => Err(SemanticError::Other(format!(
                "Self(...) constructor is only valid for structs at line {} column {}",
                call_line, call_col
            ))),
        }
    }

    /// Generates a regular function call
    fn generate_regular_function_call(
        &mut self,
        call_name: String,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let Some(symbol_id) = self.symbol_table.find_symbol_in_scope(&call_name) else {
            return Err(SemanticError::FunctionNotFound {
                name: call_name,
                pos: SourcePos::at(call_line, call_col),
            });
        };

        let symbol = self.symbol_table.get_symbol(symbol_id).unwrap();

        // Check if this is a struct initialization
        if let SymbolKind::Type(type_id) = symbol.kind {
            let Some(type_def) = self.symbol_table.get_type_checked(type_id) else {
                return Err(SemanticError::Other(format!(
                    "Unknown type id {} for symbol '{}' at {}:{}",
                    type_id, call_name, call_line, call_col
                )));
            };
            if matches!(type_def, TypeDefinition::Struct(_)) {
                return self.generate_struct_from_call(
                    FunctionCall {
                        callee: Box::new(Expression::Identifier(Identifier {
                            name: call_name.clone().into(),
                            line: call_line,
                            col: call_col,
                        })),
                        arguments,
                    },
                    type_id,
                );
            }
        }

        let func_id = match symbol.kind {
            SymbolKind::Function { func_id, .. } => func_id,
            _ => {
                return Err(SemanticError::FunctionNotFound {
                    name: call_name.clone(),
                    pos: SourcePos::at(call_line, call_col),
                });
            }
        };

        let function_def = self.symbol_table.get_function(func_id).clone();

        // A generic function called without explicit type arguments
        // (`min(a, b)` rather than `min<float>(a, b)`). Infer the type
        // arguments from the argument expressions, then re-dispatch through
        // the monomorphizing path. See `infer_type_args_from_arguments` for
        // the (deliberately narrow) set of signatures this supports.
        if !function_def.type_parameters.is_empty() {
            return self.generate_inferred_generic_call(
                symbol_id,
                func_id,
                &function_def,
                call_name,
                arguments,
                call_line,
                call_col,
            );
        }

        if let Some(inline) = self.inline_functions.get(&func_id).cloned()
            && arguments.len() == inline.param_names.len()
            && arguments
                .iter()
                .all(|(name, expression)| name.is_none() && self.inline_safe_argument(expression))
            && inline
                .param_names
                .iter()
                .all(|name| Self::inline_expression_mentions(&inline.expression, name))
        {
            let substitutions = self.inline_substitutions.clone();
            self.inline_substitutions.extend(
                inline
                    .param_names
                    .iter()
                    .cloned()
                    .zip(arguments.iter().map(|(_, expression)| expression.clone())),
            );
            let result = self.generate_expression(inline.expression);
            self.inline_substitutions = substitutions;
            let result = result?;
            if !self.types_compatible(&result, &function_def.return_type) {
                return Err(SemanticError::TypeMismatch {
                    lhs: self.type_to_string(&function_def.return_type),
                    rhs: self.type_to_string(&result),
                    pos: SourcePos::at(call_line, call_col),
                });
            }
            return Ok(result);
        }

        let ordered_exprs = self.process_arguments(
            &call_name,
            call_line,
            call_col,
            arguments,
            &function_def.param_names,
            &function_def.param_default_thunks,
            None,
        )?;

        self.push_typed_argument_list(ordered_exprs, &function_def.params, call_line, call_col)?;

        // Check if this is an intrinsic function
        if let Some(intrinsic_name) = &function_def.intrinsic_name {
            // For intrinsic functions, use InvokeHost instead of Call
            let string_id = self.add_string_constant(intrinsic_name);
            self.builder.call_host_function(string_id);
            self.normalize_retained_result(&function_def.return_type);
        } else {
            // For regular functions, use Call
            self.builder.call(symbol_id);
        }

        Ok(function_def.return_type.clone())
    }

    fn inline_safe_argument(&self, expression: &Expression) -> bool {
        match expression {
            Expression::Identifier(_)
            | Expression::IntegerLiteral(_)
            | Expression::FloatLiteral(_)
            | Expression::StringLiteral(_)
            | Expression::BooleanLiteral(_) => true,
            Expression::Unary { right, .. } => self.inline_safe_argument(right),
            Expression::Binary { left, right, .. } => {
                self.inline_safe_argument(left) && self.inline_safe_argument(right)
            }
            _ => false,
        }
    }

    fn inline_expression_mentions(expression: &Expression, name: &InternedString) -> bool {
        match expression {
            Expression::Identifier(identifier) => identifier.name == *name,
            Expression::Unary { right, .. } => Self::inline_expression_mentions(right, name),
            Expression::Binary { left, right, .. } => {
                Self::inline_expression_mentions(left, name)
                    || Self::inline_expression_mentions(right, name)
            }
            Expression::FieldAccess { object, .. } => {
                Self::inline_expression_mentions(object, name)
            }
            Expression::ArrayIndex { array, index, .. } => {
                Self::inline_expression_mentions(array, name)
                    || Self::inline_expression_mentions(index, name)
            }
            _ => false,
        }
    }

    /// Generate a call to a generic function that was written **without**
    /// explicit type arguments (`min(a, b)` rather than `min<float>(a, b)`),
    /// inferring the type arguments from the argument expressions.
    ///
    /// Inference here is deliberately narrow: it only applies when every
    /// declared parameter type is a *bare type-parameter name* (the
    /// `fn min<T: Ord>(a: T, b: T) -> T` shape). That covers the builtin
    /// ordering/‌math generics without pulling a general unifier into codegen,
    /// and it means no contextual coercion is lost — a bare type parameter
    /// imposes no expected type on its argument, so emitting the argument
    /// with no expected type and reading back its natural type is exact.
    ///
    /// Anything more structural (`fn f<T>(xs: array<T>)`) still requires an
    /// explicit turbofish, and says so in the error.
    #[allow(clippy::too_many_arguments)]
    fn generate_inferred_generic_call(
        &mut self,
        symbol_id: SymbolId,
        func_id: u32,
        function_def: &crate::semantic::Function,
        call_name: String,
        arguments: CallArgs,
        call_line: usize,
        call_col: usize,
    ) -> SaResult<Type> {
        let Some(generic_param_types) = function_def.generic_param_types.as_ref() else {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("generic function '{}'", call_name),
                rhs: "missing generic parameter types".to_string(),
                pos: SourcePos::at(call_line, call_col),
            });
        };

        // Map each parameter position to the type-parameter name it names
        // directly, bailing out (with a turbofish hint) on any other shape.
        let mut param_slots: Vec<InternedString> = Vec::with_capacity(generic_param_types.len());
        for parsed in generic_param_types.iter() {
            let crate::ast::Type::Identifier(ident) = parsed else {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            };
            if !function_def.type_parameters.contains(&ident.name) {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            }
            param_slots.push(ident.name.clone());
        }

        // A generic function's parameter types are placeholders until
        // monomorphization, so no default thunk exists yet: an omitted
        // defaulted argument here cannot be typed, and the call needs an
        // explicit turbofish instead.
        let ordered_exprs = self.process_arguments(
            &call_name,
            call_line,
            call_col,
            arguments,
            &function_def.param_names,
            &vec![None; function_def.param_names.len()],
            None,
        )?;

        if ordered_exprs.len() != param_slots.len() {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("{} args expected", param_slots.len()),
                rhs: format!("{} provided", ordered_exprs.len()),
                pos: SourcePos::at(call_line, call_col),
            });
        }

        // Emit the arguments (order matters: they must sit on the stack below
        // the call) and record each one's natural type as we go.
        let mut bindings: std::collections::HashMap<InternedString, Type> =
            std::collections::HashMap::new();
        for (arg_slot, slot) in ordered_exprs.into_iter().zip(param_slots.iter()) {
            let super::args::ArgSlot::Provided(expr) = arg_slot else {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            };
            let move_info = self.compute_move_info(&expr);
            let arg_ty = self.generate_expression_with_expected_type(expr, None)?;
            if let Some((id, is_param)) = move_info {
                if is_param {
                    self.mark_param_moved(id);
                } else {
                    self.mark_variable_moved(id);
                }
            }

            match bindings.get(slot) {
                None => {
                    bindings.insert(slot.clone(), arg_ty);
                }
                Some(bound) if *bound == arg_ty => {}
                Some(bound) => {
                    return Err(SemanticError::TypeMismatch {
                        lhs: format!(
                            "type parameter '{}' of '{}' already inferred as {}",
                            slot,
                            call_name,
                            self.type_to_string(bound)
                        ),
                        rhs: format!("argument of type {}", self.type_to_string(&arg_ty)),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
            }
        }

        // Every type parameter must have been pinned by some argument.
        let mut type_args: Vec<Type> = Vec::with_capacity(function_def.type_parameters.len());
        for name in function_def.type_parameters.iter() {
            let Some(ty) = bindings.get(name) else {
                return Err(Self::explicit_type_args_required(
                    &call_name, call_line, call_col,
                ));
            };
            type_args.push(ty.clone());
        }

        // Monomorphize only emits metadata (and queues body generation), so
        // it is safe to run after the arguments have already been emitted.
        let (_addr, mono_func_id, mono_symbol_id) =
            self.monomorphize_function(func_id, type_args, &call_name, call_line, call_col)?;

        let mono_def = self.symbol_table.get_function(mono_func_id).clone();
        if let Some(intrinsic_name) = &mono_def.intrinsic_name {
            let string_id = self.add_string_constant(intrinsic_name);
            self.builder.call_host_function(string_id);
            self.normalize_retained_result(&mono_def.return_type);
        } else {
            let _ = symbol_id;
            self.builder.call(mono_symbol_id);
        }
        Ok(mono_def.return_type.clone())
    }

    fn explicit_type_args_required(
        call_name: &str,
        call_line: usize,
        call_col: usize,
    ) -> SemanticError {
        SemanticError::TypeMismatch {
            lhs: format!("generic function '{}'", call_name),
            rhs: format!(
                "type arguments could not be inferred; call it with explicit \
                 type arguments, e.g. `{}<int>(...)`",
                call_name
            ),
            pos: SourcePos::at(call_line, call_col),
        }
    }

    /// Tries to generate a cross-module static method call or enum variant construction.
    /// Handles patterns like `module.Type.method(...)` or `module.Enum.Variant(...)`.
    fn try_generate_cross_module_static_call(
        &mut self,
        module_ident: &Identifier,
        type_field: &Identifier,
        method_field: &Identifier,
        callee_expr: Expression,
        arguments: CallArgs,
    ) -> SaResult<Option<Type>> {
        // Check if module_ident refers to a module
        let Some(sym_id) = self.symbol_table.find_symbol_in_scope(&module_ident.name) else {
            return Ok(None);
        };
        let Some(sym) = self.symbol_table.get_symbol(sym_id) else {
            return Ok(None);
        };
        if !matches!(sym.kind, SymbolKind::Module(_)) {
            return Ok(None);
        }

        // Resolve the qualified type name (e.g., "module.Type")
        let qualified_name = format!("{}.{}", module_ident.name, type_field.name);
        let Ok(ty) =
            self.resolve_qualified_type_name(&qualified_name, module_ident.line, module_ident.col)
        else {
            return Ok(None);
        };

        match ty {
            Type::Enum(type_id) => {
                if self.is_enum_variant(type_id, &method_field.name) {
                    let result =
                        self.generate_enum_variant_from_call(callee_expr, arguments, type_id)?;
                    return Ok(Some(result));
                }
                let result =
                    self.generate_external_static_method_call(type_id, method_field, arguments)?;
                Ok(Some(result))
            }
            Type::Struct(type_id) => {
                let result =
                    self.generate_external_static_method_call(type_id, method_field, arguments)?;
                Ok(Some(result))
            }
            _ => Ok(None),
        }
    }

    /// Generates a static (non-instance) method call on a cross-module type.
    fn generate_external_static_method_call(
        &mut self,
        type_id: u32,
        field: &Identifier,
        arguments: CallArgs,
    ) -> SaResult<Type> {
        let (source_module_path, type_name, function_def, mapped_return_type) =
            self.resolve_external_method(type_id, field)?;

        if function_def.is_associated_value {
            return Err(SemanticError::Other(format!(
                "Associated value '{}.{}' is accessed without parentheses",
                type_name, field.name
            )));
        }

        if Self::method_has_self_receiver(&function_def) {
            return Err(SemanticError::Other(format!(
                "Instance method '{}.{}' cannot be called as a static method",
                type_name, field.name
            )));
        }

        let ordered_exprs = self.process_arguments(
            &format!("{}.{}", type_name, field.name),
            field.line,
            field.col,
            arguments,
            &function_def.param_names,
            &function_def.param_default_thunks,
            Some(&source_module_path),
        )?;

        // Map parameter types from source module
        let imported_module = self
            .imported_modules
            .get(&source_module_path)
            .unwrap()
            .clone();
        let mut type_map = std::collections::HashMap::new();
        let mapped_params: Vec<Type> = function_def
            .params
            .iter()
            .map(|p| self.map_type_from_module(&imported_module, p, &mut type_map))
            .collect::<SaResult<Vec<_>>>()?;

        self.push_typed_argument_list(ordered_exprs, &mapped_params, field.line, field.col)?;

        // Emit CallExternal for cross-module static method call
        let module_path_idx = self.add_string_constant(&source_module_path);
        let method_qualified_name = format!("{}.{}", type_name, field.name);
        let symbol_name_idx = self.add_string_constant(&method_qualified_name);
        self.builder.call_external(module_path_idx, symbol_name_idx);

        Ok(mapped_return_type)
    }
}
