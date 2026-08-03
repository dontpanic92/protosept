use crate::ast::{Expression, Identifier};
use crate::errors::SemanticError;
use crate::errors::SourcePos;
use crate::intern::InternedString;
use crate::semantic::Type;

use super::defaults::DefaultThunkRef;
use super::{Generator, SaResult};

/// One resolved argument position: either an expression written at the call
/// site, or a reference to the default-value thunk compiled in the module that
/// *declares* the parameter/field.
///
/// Splicing the default's AST into the caller instead (as this used to do) made
/// it resolve in the caller's scope, which is `specs/language-gaps.md` #25.
pub(crate) enum ArgSlot {
    Provided(Expression),
    Default(DefaultThunkRef),
}

impl Generator {
    /// Compute move info for an expression (identifier referring to non-Copy local/param).
    /// Compute move info for an expression. Returns (id, is_param) if the value would be moved.
    pub(crate) fn compute_move_info(&self, expr: &Expression) -> Option<(u32, bool)> {
        if let Expression::Identifier(ident) = expr {
            if let Some(var_id) = self
                .local_scope
                .as_ref()
                .unwrap()
                .find_variable(&ident.name)
            {
                let ty = self.local_scope.as_ref().unwrap().get_variable_type(var_id);
                if !ty.is_copy_treated(&self.symbol_table) {
                    return Some((var_id, false));
                }
            } else if let Some(param_id) =
                self.local_scope.as_ref().unwrap().find_param(&ident.name)
            {
                let ty = self.local_scope.as_ref().unwrap().get_param_type(param_id);
                if !ty.is_copy_treated(&self.symbol_table) {
                    return Some((param_id, true));
                }
            }
        }
        None
    }

    /// Process arguments (positional or named) and map them to parameters/fields.
    /// Returns ordered slots matching the parameter/field order; an omitted
    /// argument becomes a reference to the owning module's default thunk.
    ///
    /// `owner_module` is the module that declares the parameters — `None` for a
    /// declaration in the module being compiled.
    pub(crate) fn process_arguments(
        &self,
        call_name: &str,
        call_line: usize,
        call_col: usize,
        arguments: Vec<(Option<Identifier>, Expression)>,
        param_names: &[InternedString],
        param_default_thunks: &[Option<InternedString>],
        owner_module: Option<&InternedString>,
    ) -> SaResult<Vec<ArgSlot>> {
        let default_slot = |i: usize| -> Option<ArgSlot> {
            param_default_thunks
                .get(i)
                .and_then(|o| o.clone())
                .map(|name| {
                    ArgSlot::Default(DefaultThunkRef {
                        module_path: owner_module.cloned(),
                        name,
                    })
                })
        };

        let has_named = arguments.iter().any(|(n, _)| n.is_some());
        let has_positional = arguments.iter().any(|(n, _)| n.is_none());

        if has_named && has_positional {
            return Err(SemanticError::MixedNamedAndPositional {
                name: call_name.to_string(),
                pos: SourcePos::at(call_line, call_col),
            });
        }

        let mut ordered_exprs: Vec<ArgSlot> = Vec::with_capacity(param_names.len());

        if has_named {
            // Named arguments: build a map and order by parameters
            let mut arg_map = std::collections::HashMap::new();
            for (name_opt, expr) in arguments.into_iter() {
                if let Some(name) = name_opt {
                    if arg_map.insert(name.name.clone(), expr).is_some() {
                        return Err(SemanticError::Other(format!(
                            "Duplicate named argument '{}' provided to '{}'",
                            name.name, call_name
                        )));
                    }
                }
            }

            // For each parameter, use provided arg or default
            for (i, param_name) in param_names.iter().enumerate() {
                if let Some(expr) = arg_map.remove(param_name) {
                    ordered_exprs.push(ArgSlot::Provided(expr));
                } else if let Some(slot) = default_slot(i) {
                    ordered_exprs.push(slot);
                } else {
                    return Err(SemanticError::MissingArgument {
                        param_name: param_name.to_string(),
                        func_name: call_name.to_string(),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
            }

            if !arg_map.is_empty() {
                return Err(SemanticError::Other(format!(
                    "Unknown named arguments provided: {:?}",
                    arg_map.keys().collect::<Vec<_>>()
                )));
            }
        } else {
            // Positional arguments: order must match parameters
            if arguments.len() > param_names.len() {
                return Err(SemanticError::TypeMismatch {
                    lhs: format!("expected {} args", param_names.len()),
                    rhs: format!("{} provided", arguments.len()),
                    pos: SourcePos::at(call_line, call_col),
                });
            }

            for (_name_opt, expr) in arguments.into_iter() {
                ordered_exprs.push(ArgSlot::Provided(expr));
            }

            // Fill missing with defaults
            for i in ordered_exprs.len()..param_names.len() {
                if let Some(slot) = default_slot(i) {
                    ordered_exprs.push(slot);
                } else {
                    return Err(SemanticError::MissingArgument {
                        param_name: param_names[i].to_string(),
                        func_name: call_name.to_string(),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
            }
        }

        Ok(ordered_exprs)
    }

    pub(crate) fn push_typed_argument_list(
        &mut self,
        arguments: Vec<ArgSlot>,
        param_types: &[Type],
        call_line: usize,
        call_col: usize,
    ) -> SaResult<()> {
        if arguments.len() != param_types.len() {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("{} args expected", param_types.len()),
                rhs: format!("{} provided", arguments.len()),
                pos: SourcePos::at(call_line, call_col),
            });
        }

        for (slot, param_ty) in arguments.into_iter().zip(param_types.iter()) {
            let expr = match slot {
                ArgSlot::Provided(expr) => expr,
                ArgSlot::Default(thunk) => {
                    // The thunk was type-checked against the declared type in
                    // its own module, so its result needs no further coercion.
                    self.emit_default_thunk_call(&thunk)?;
                    continue;
                }
            };

            // Check if this expression involves a move (before consuming it)
            let move_info = self.compute_move_info(&expr);

            let arg_ty = self.generate_expression_with_expected_type(expr, Some(param_ty))?;

            // Mark variable as moved if needed
            if let Some((id, is_param)) = move_info {
                if is_param {
                    self.mark_param_moved(id);
                } else {
                    self.mark_variable_moved(id);
                }
            }

            match (param_ty, &arg_ty) {
                (Type::Reference(param_inner), Type::Reference(arg_inner))
                | (Type::Reference(param_inner), Type::RefMut(arg_inner))
                | (Type::RefMut(param_inner), Type::RefMut(arg_inner)) => {
                    // `refmut<T>` coerces to a `ref<T>` parameter; `ref<T>` does NOT
                    // satisfy a `refmut<T>` parameter (handled by the guards below).
                    if **param_inner != **arg_inner {
                        return Err(SemanticError::TypeMismatch {
                            lhs: arg_ty.to_string(),
                            rhs: param_ty.to_string(),
                            pos: SourcePos::at(call_line, call_col),
                        });
                    }
                }
                (Type::Reference(_), _) | (Type::RefMut(_), _) => {
                    return Err(SemanticError::TypeMismatch {
                        lhs: arg_ty.to_string(),
                        rhs: param_ty.to_string(),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
                (_, Type::Reference(_)) | (_, Type::RefMut(_)) => {
                    // No implicit deref: `ref`/`refmut` values cannot be passed to non-ref parameters.
                    return Err(SemanticError::TypeMismatch {
                        lhs: arg_ty.to_string(),
                        rhs: param_ty.to_string(),
                        pos: SourcePos::at(call_line, call_col),
                    });
                }
                _ => {
                    // Check type compatibility for non-ref parameters
                    if !self.types_compatible(&arg_ty, param_ty) {
                        return Err(SemanticError::TypeMismatch {
                            lhs: format!("argument type {}", arg_ty.to_string()),
                            rhs: format!("parameter type {}", param_ty.to_string()),
                            pos: SourcePos::at(call_line, call_col),
                        });
                    }
                }
            }
        }

        Ok(())
    }

    pub(crate) fn process_positional_arguments(
        &self,
        call_name: &str,
        call_line: usize,
        call_col: usize,
        arguments: Vec<(Option<Identifier>, Expression)>,
        expected_count: usize,
    ) -> SaResult<Vec<ArgSlot>> {
        let mut ordered_exprs = Vec::with_capacity(arguments.len());
        for (name_opt, expr) in arguments {
            if let Some(name) = name_opt {
                return Err(SemanticError::Other(format!(
                    "'{}' does not accept named argument '{}' at line {} column {}",
                    call_name, name.name, call_line, call_col
                )));
            }
            ordered_exprs.push(ArgSlot::Provided(expr));
        }

        if ordered_exprs.len() != expected_count {
            return Err(SemanticError::TypeMismatch {
                lhs: format!("{} args expected", expected_count),
                rhs: format!("{} provided", ordered_exprs.len()),
                pos: SourcePos::at(call_line, call_col),
            });
        }

        Ok(ordered_exprs)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expression, Identifier};

    struct DummyProvider;
    impl crate::ModuleProvider for DummyProvider {
        fn load_module(&self, _module_path: &str) -> Option<String> {
            None
        }

        fn clone_boxed(&self) -> Box<dyn crate::ModuleProvider> {
            Box::new(DummyProvider)
        }
    }

    fn mk_gen() -> Generator {
        Generator::new(Box::new(DummyProvider))
    }

    #[test]
    fn mixed_named_positional_args_error() {
        let g = mk_gen();
        let args = vec![
            (None, Expression::IntegerLiteral(1)),
            (
                Some(Identifier {
                    name: "x".into(),
                    line: 0,
                    col: 0,
                }),
                Expression::IntegerLiteral(2),
            ),
        ];
        let res = g.process_arguments(
            "foo",
            0,
            0,
            args,
            &["a".into(), "b".into()],
            &[None, None],
            None,
        );
        assert!(matches!(
            res,
            Err(SemanticError::MixedNamedAndPositional { .. })
        ));
    }

    #[test]
    fn fills_defaults_for_missing_args() {
        let g = mk_gen();
        let args = vec![(None, Expression::IntegerLiteral(1))];
        let res = g
            .process_arguments(
                "foo",
                0,
                0,
                args,
                &["a".into(), "b".into()],
                &[None, Some("$default$0$foo$1".into())],
                None,
            )
            .unwrap();
        assert_eq!(res.len(), 2);
        assert!(matches!(res[1], ArgSlot::Default(_)));
    }

    #[test]
    fn compute_move_info_none_for_literal() {
        let g = mk_gen();
        let expr = Expression::IntegerLiteral(1);
        assert!(g.compute_move_info(&expr).is_none());
    }
}
