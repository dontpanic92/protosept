use crate::ast::Expression;
use crate::errors::SemanticError;
use crate::lexer::TokenType;
use crate::semantic::{Type, TypeDefinition};

use super::{Generator, SaResult};

impl Generator {
    pub(super) fn normalize_retained_result(&mut self, ty: &Type) {
        fn needs_normalization(ty: &Type) -> bool {
            match ty {
                Type::RetainedReference(_) => true,
                Type::Nullable(inner) => needs_normalization(inner),
                _ => false,
            }
        }
        if !needs_normalization(ty) {
            return;
        }
        match ty {
            Type::RetainedReference(_) => self.builder.box_to_reference(),
            Type::Nullable(inner) => {
                self.builder.dup();
                self.builder.is_null();
                let skip = self.builder.next_address();
                self.builder.jif(0);
                self.builder.force_unwrap();
                self.normalize_retained_result(inner);
                self.builder.wrap_nullable();
                let end = self.builder.next_address();
                self.builder.patch_jump_address(skip, end);
            }
            _ => {}
        }
    }

    pub(super) fn parsed_type_has_view(ty: &crate::ast::Type) -> bool {
        use crate::ast::Type as Parsed;
        match ty {
            Parsed::Reference(_) | Parsed::RefMut(_) => true,
            Parsed::RetainedReference(inner) | Parsed::Array(inner) | Parsed::Nullable(inner) => {
                Self::parsed_type_has_view(inner)
            }
            Parsed::Tuple(elements) => elements.iter().any(Self::parsed_type_has_view),
            Parsed::Generic { type_args, .. } => type_args.iter().any(Self::parsed_type_has_view),
            Parsed::Identifier(_) | Parsed::Function { .. } => false,
        }
    }

    pub(super) fn generate_destructure_source(&mut self, expression: Expression) -> SaResult<Type> {
        let ty = self.generate_expression_with_expected_type(expression, None)?;
        match ty {
            Type::Reference(inner)
            | Type::RefMut(inner)
            | Type::BoxType(inner)
            | Type::RetainedReference(inner) => {
                if !inner.is_copy_treated(&self.symbol_table) {
                    return Err(SemanticError::Other(
                        "Cannot destructure non-Copy contents through a reference".into(),
                    ));
                }
                self.builder.view_load();
                Ok(*inner)
            }
            other => Ok(other),
        }
    }

    pub(super) fn adapt_method_receiver(&mut self, actual: &Type, expected: &Type) {
        match expected {
            Type::Reference(_) | Type::RefMut(_) => self.builder.view_location(),
            Type::RetainedReference(_) => self.builder.box_to_reference(),
            _ if matches!(actual, Type::Struct(_) | Type::Enum(_)) => {
                self.builder.view_load();
                self.emit_value_copy(expected);
            }
            _ => {}
        }
    }
    pub(super) fn contains_element_place(expression: &Expression) -> bool {
        match expression {
            Expression::ArrayIndex { .. } => true,
            Expression::FieldAccess { object, .. } => Self::contains_element_place(object),
            Expression::Unary { right, .. } => Self::contains_element_place(right),
            _ => false,
        }
    }

    pub(super) fn supports_fixed_place(&self, expression: &Expression) -> bool {
        if Self::contains_element_place(expression) {
            return false;
        }
        match expression {
            Expression::Identifier(identifier) => self.local_scope.as_ref().is_some_and(|scope| {
                scope.find_variable(&identifier.name).is_some()
                    || scope.find_param(&identifier.name).is_some()
            }),
            Expression::FieldAccess { object, .. } => {
                self.supports_fixed_place(object)
                    && !matches!(self.infer_place_type(object), Some(Type::Tuple(_)))
            }
            Expression::Unary { operator, .. } => operator.token_type == TokenType::Multiply,
            _ => false,
        }
    }

    pub(super) fn check_exposed_move(&self, expression: &Expression, ty: &Type) -> SaResult<()> {
        if ty.is_copy_treated(&self.symbol_table) {
            return Ok(());
        }
        let exposed = match expression {
            Expression::Identifier(identifier) => self.local_scope.as_ref().is_some_and(|scope| {
                scope
                    .find_variable(&identifier.name)
                    .is_some_and(|id| scope.exposed.contains(&(id, false)))
                    || scope
                        .find_param(&identifier.name)
                        .is_some_and(|id| scope.exposed.contains(&(id, true)))
            }),
            Expression::FieldAccess { object, .. } => {
                matches!(
                    self.infer_place_type(object),
                    Some(
                        Type::Reference(_)
                            | Type::RefMut(_)
                            | Type::RetainedReference(_)
                            | Type::BoxType(_)
                    )
                ) || self.check_exposed_move(object, ty).is_err()
            }
            Expression::ArrayIndex { array, .. } => {
                matches!(
                    self.infer_place_type(array),
                    Some(
                        Type::Reference(_)
                            | Type::RefMut(_)
                            | Type::RetainedReference(_)
                            | Type::BoxType(_)
                    )
                ) || self.check_exposed_move(array, ty).is_err()
            }
            _ => false,
        };
        if exposed {
            return Err(SemanticError::Other(
                "Cannot move non-Copy contents out of address-exposed storage".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn generate_place_assignment(
        &mut self,
        place: Expression,
        rhs: Expression,
    ) -> SaResult<Type> {
        let ty = self.generate_temporary_place_address(place, true)?;
        if matches!(ty, Type::Proto(_) | Type::ProtoGeneric { .. }) {
            return Err(SemanticError::Other(
                "Cannot replace an erased protocol referent; replace its reference handle instead"
                    .into(),
            ));
        }
        let actual = self.generate_expression_with_expected_type(rhs, Some(&ty))?;
        if !self.types_compatible(&actual, &ty) {
            return Err(SemanticError::TypeMismatch {
                lhs: actual.to_string(),
                rhs: ty.to_string(),
                pos: None,
            });
        }
        self.builder.location_store();
        Ok(Type::Primitive(crate::semantic::PrimitiveType::Unit))
    }

    pub(super) fn emit_capability_conversion(&mut self, actual: &Type, expected: &Type) -> bool {
        match (actual, expected) {
            (Type::BoxType(a), Type::RetainedReference(e))
            | (Type::BoxType(a), Type::RefMut(e))
            | (Type::BoxType(a), Type::Reference(e))
                if a == e =>
            {
                self.builder.box_to_reference();
                if !matches!(expected, Type::RetainedReference(_)) {
                    self.builder
                        .add_instruction(crate::bytecode::Instruction::ScopedView);
                }
                true
            }
            (Type::RetainedReference(a), Type::RefMut(e))
            | (Type::RetainedReference(a), Type::Reference(e))
            | (Type::RefMut(a), Type::Reference(e))
                if a == e =>
            {
                self.builder
                    .add_instruction(crate::bytecode::Instruction::ScopedView);
                true
            }
            _ => false,
        }
    }
    pub(super) fn generate_address_of(&mut self, expression: Expression) -> SaResult<Type> {
        let ty = self.generate_place_address(expression, true, true)?;
        self.builder.box_to_reference();
        Ok(Type::RetainedReference(Box::new(ty)))
    }

    pub(super) fn generate_place_address(
        &mut self,
        expression: Expression,
        writable: bool,
        retained: bool,
    ) -> SaResult<Type> {
        self.generate_place_address_impl(expression, writable, retained, true)
    }

    pub(super) fn generate_temporary_place_address(
        &mut self,
        expression: Expression,
        writable: bool,
    ) -> SaResult<Type> {
        self.generate_place_address_impl(expression, writable, false, false)
    }

    fn generate_place_address_impl(
        &mut self,
        expression: Expression,
        writable: bool,
        retained: bool,
        expose: bool,
    ) -> SaResult<Type> {
        let ty = match expression {
            Expression::Identifier(identifier) => {
                let scope = self.local_scope.as_ref().ok_or_else(|| {
                    SemanticError::Other("Module bindings are not addressable".into())
                })?;
                let (index, parameter, ty, mutable) =
                    if let Some(index) = scope.find_variable(&identifier.name) {
                        if self.is_variable_moved(index) {
                            return Err(SemanticError::UseAfterMove {
                                name: identifier.name.to_string(),
                                pos: identifier.pos(),
                            });
                        }
                        (
                            index,
                            false,
                            scope.get_variable_type(index),
                            scope.is_variable_mutable(index),
                        )
                    } else if let Some(index) = scope.find_param(&identifier.name) {
                        if self.is_param_moved(index) {
                            return Err(SemanticError::UseAfterMove {
                                name: identifier.name.to_string(),
                                pos: identifier.pos(),
                            });
                        }
                        (index, true, scope.get_param_type(index), false)
                    } else {
                        return Err(SemanticError::Other(format!(
                            "'{}' is not an addressable local or parameter",
                            identifier.name
                        )));
                    };
                if writable && !mutable {
                    return Err(SemanticError::Other(format!(
                        "Cannot take a mutable reference to immutable binding '{}'",
                        identifier.name
                    )));
                }
                if expose {
                    self.local_scope
                        .as_mut()
                        .unwrap()
                        .exposed
                        .insert((index, parameter));
                }
                if parameter {
                    self.builder.address_parameter(index);
                } else {
                    self.builder.address_local(index);
                }
                ty
            }
            Expression::FieldAccess { object, field } => {
                let object_ty = match self.infer_place_type(&object) {
                    Some(
                        Type::RetainedReference(_)
                        | Type::BoxType(_)
                        | Type::Reference(_)
                        | Type::RefMut(_),
                    ) => {
                        let wrapper = self.generate_expression(*object)?;
                        self.emit_referent_location(wrapper, writable, retained)?
                    }
                    None if !self.supports_fixed_place(&object)
                        && !matches!(
                            *object,
                            Expression::Identifier(_) | Expression::FieldAccess { .. }
                        ) =>
                    {
                        let ty = self.generate_expression(*object)?;
                        match ty {
                            Type::RetainedReference(_)
                            | Type::BoxType(_)
                            | Type::Reference(_)
                            | Type::RefMut(_) => {
                                self.emit_referent_location(ty, writable, retained)?
                            }
                            other => {
                                self.builder.location_alloc();
                                other
                            }
                        }
                    }
                    _ => self.generate_place_address_impl(*object, writable, retained, expose)?,
                };
                let Type::Struct(type_id) = object_ty else {
                    return Err(SemanticError::Other(
                        "Only fixed-layout struct fields support persistent addresses".into(),
                    ));
                };
                let TypeDefinition::Struct(structure) = self.symbol_table.get_type(type_id) else {
                    return Err(SemanticError::Other("Expected a struct place".into()));
                };
                let structure = structure.clone();
                let (index, (_, ty)) = structure
                    .fields
                    .iter()
                    .enumerate()
                    .find(|(_, (name, _))| name == &field.name)
                    .ok_or_else(|| {
                        SemanticError::Other(format!("Unknown field '{}'", field.name))
                    })?;
                self.ensure_struct_field_visible(
                    &structure,
                    index,
                    &field.name,
                    field.line,
                    field.col,
                )?;
                self.builder.project_field(index as u32);
                ty.clone()
            }
            Expression::Unary { operator, right } if operator.token_type == TokenType::Multiply => {
                let wrapper = self.generate_expression(*right)?;
                self.emit_referent_location(wrapper, writable, retained)?
            }
            Expression::ArrayIndex { array, index, .. } => {
                if retained {
                    return Err(SemanticError::Other(
                        "Collection elements and map entries do not support persistent addresses"
                            .into(),
                    ));
                }
                let owner_ty = match self.infer_place_type(&array) {
                    Some(
                        Type::RetainedReference(_)
                        | Type::BoxType(_)
                        | Type::Reference(_)
                        | Type::RefMut(_),
                    ) => {
                        let wrapper = self.generate_expression(*array)?;
                        self.emit_referent_location(wrapper, writable, false)?
                    }
                    _ => self.generate_place_address_impl(*array, writable, false, expose)?,
                };
                let (index_ty, element_ty) = match owner_ty {
                    Type::Array(element) => (
                        Type::Primitive(crate::semantic::PrimitiveType::Int),
                        *element,
                    ),
                    Type::Map(key, value) => (*key, *value),
                    _ => {
                        return Err(SemanticError::Other(
                            "Scoped element views require an array or map place".into(),
                        ));
                    }
                };
                let actual =
                    self.generate_expression_with_expected_type(*index, Some(&index_ty))?;
                if actual != index_ty {
                    return Err(SemanticError::TypeMismatch {
                        lhs: actual.to_string(),
                        rhs: index_ty.to_string(),
                        pos: None,
                    });
                }
                self.builder
                    .add_instruction(crate::bytecode::Instruction::ProjectElement);
                element_ty
            }
            other => {
                let ty = self.generate_expression_with_expected_type(other, None)?;
                self.builder.location_alloc();
                ty
            }
        };
        if retained && self.type_contains_ref(&ty) {
            return Err(SemanticError::Other(
                "Cannot retain a location containing a non-escapable borrowed view".into(),
            ));
        }
        Ok(ty)
    }

    fn emit_referent_location(
        &mut self,
        wrapper: Type,
        writable: bool,
        retained: bool,
    ) -> SaResult<Type> {
        match wrapper {
            Type::RetainedReference(inner) | Type::BoxType(inner) => {
                self.builder.box_to_reference();
                Ok(*inner)
            }
            Type::Reference(_) if writable => Err(SemanticError::Other(
                "Cannot gain write access through a read-only borrowed view".into(),
            )),
            Type::Reference(_) | Type::RefMut(_) if retained => Err(SemanticError::Other(
                "Cannot upgrade a non-escapable borrowed view to a retained reference".into(),
            )),
            Type::Reference(inner) | Type::RefMut(inner) => {
                self.builder.view_location();
                Ok(*inner)
            }
            other => Err(SemanticError::Other(format!(
                "Cannot dereference non-reference type '{}'",
                other.to_string()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::Module;
    use crate::interpreter::context::{Context, Data};
    use crate::lexer::{Lexer, TokenType};
    use crate::parser::Parser;
    use crate::{BuiltinModuleProvider, NoModuleProvider};

    fn compile(source: &str) -> SaResult<Module> {
        let mut lexer = Lexer::new(source.into());
        let mut tokens = Vec::new();
        loop {
            let token = lexer.next_token();
            if token.token_type == TokenType::EOF {
                break;
            }
            tokens.push(token);
        }
        let mut parser = Parser::new(tokens);
        let statements = parser.parse().expect("parse managed-reference test");
        Generator::new(Box::new(BuiltinModuleProvider::new(Box::new(
            NoModuleProvider,
        ))))
        .generate(statements)
    }

    fn run(source: &str) -> Data {
        crate::run(compile(source).expect("compile"), "entry").expect("run")
    }

    #[test]
    fn returned_locations_survive_creator_exit_and_forced_gc() {
        let module = compile(
            "fn make() -> &int { let mut value = 1; let r = &value; value = 42; r }
                 fn read(value: &int) -> int { *value }",
        )
        .unwrap();
        let module = Module::from_bytes(&module.to_bytes()).unwrap();
        let mut context = Context::new();
        context.load_module(module);
        context.push_function("make", vec![]);
        context.resume().unwrap();
        let reference = context.stack[0].stack.pop().unwrap();
        let root = context.add_external_root(reference.clone());
        context.collect_garbage().unwrap();
        context.push_function("read", vec![reference]);
        context.resume().unwrap();
        assert_eq!(context.stack[0].stack.pop(), Some(Data::Int(42)));
        context.remove_external_root(root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0);
    }

    #[test]
    fn field_identity_follows_same_type_parent_replacement() {
        assert_eq!(
            run("struct Point(pub x: int);
                 fn entry() -> int {
                     let mut point = Point(1);
                     let first = &point.x;
                     let second = &point.x;
                     point = Point(2);
                     *first = 3;
                     if first == second { point.x } else { 0 }
                 }",),
            Data::Int(3)
        );
    }

    #[test]
    fn capabilities_reduce_without_allocating_new_identity() {
        assert_eq!(
            run("fn increase(value: refmut<int>) { *value += 1; }
                 fn entry() -> int {
                     let owned = box(7);
                     let retained: &int = owned;
                     let readonly: ref<int> = retained;
                     increase(retained);
                     *readonly
                 }",),
            Data::Int(8)
        );
    }

    #[test]
    fn generic_and_closure_transport_preserve_reference_identity() {
        assert_eq!(
            run("fn identity<T>(value: T) -> T { value }
                 fn make() -> fn() -> int {
                     let mut value = 4;
                     let retained = identity(&value);
                     () => *retained
                 }
                 fn entry() -> int { let callback = make(); callback() }",),
            Data::Int(4)
        );
    }

    #[test]
    fn shadowing_and_loop_bindings_create_fresh_locations() {
        assert_eq!(
            run("fn entry() -> int {
                     let mut value = 1;
                     let old = &value;
                     { let mut value = 99; let newer = &value; *newer = 7; };
                     let mut captured = &0;
                     let mut i = 0;
                     while i < 2 {
                         let mut fresh = i;
                         if i == 0 { captured = &fresh; };
                         i += 1;
                     };
                     *old * 10 + *captured
                 }",),
            Data::Int(10)
        );
    }

    #[test]
    fn immutable_places_views_and_collection_slots_cannot_be_retained() {
        for source in [
            "fn entry() { let value = 1; let r = &value; }",
            "fn entry() { let owned = box(1); let r = &owned; }",
            "fn entry() { let mut value = 1; let mut view = refmut(value); let r = &view; }",
            "fn entry() { let mut value = 1; let view = ref(value); let r = &(*view); }",
            "fn entry() { let mut values = [1]; let r = &values[0]; }",
            "struct Point(pub x: int); fn entry() { let mut values = [Point(1)]; let r = &values[0].x; }",
            "fn entry() { let mut values = {1: 2}; let r = &values[1]; }",
            "fn entry() { let mut value = 1; let r: &?int = &value; }",
            "struct Point(pub x: int); fn entry() { let mut value = Point(1); let r = &value; let moved = value; }",
            "struct Point(pub x: int); fn entry() { let mut value = Point(1); let r = &value; let moved = () => value.x; }",
        ] {
            assert!(compile(source).is_err(), "unexpectedly accepted: {source}");
        }
    }

    #[test]
    fn public_parser_supports_reference_syntax_beside_bitwise_operators() {
        let module = crate::compile("fn entry() -> int { let r: &&int = &&3; let mut bits = **r & 7; bits ^= 1; bits &= 3; bits }".into()).unwrap();
        assert_eq!(crate::run(module, "entry").unwrap(), Data::Int(2));
    }

    #[test]
    fn method_receiver_and_projected_protocol_keep_the_current_owner() {
        assert_eq!(
            run("proto Readable { fn get(ref self) -> int; }
                 struct[Readable] Point(pub x: int) {
                     fn get(ref self) -> int { self.x }
                     fn increase(refmut self, amount: int) { self.x += amount; }
                 }
                 struct Holder(pub point: Point);
                 fn make() -> &Readable {
                     let mut holder = Holder(Point(1));
                     let point = &holder.point;
                     point.increase(2);
                     let erased = point as &Readable;
                     holder = Holder(Point(7));
                     erased
                 }
                 fn entry() -> int { let erased = make(); erased.get() }",),
            Data::Int(7)
        );
    }

    #[test]
    fn nullable_identity_and_box_conversion_use_the_same_location() {
        assert_eq!(
            run("fn entry() -> bool {
                    let a = box(1);
                    let b = box(1);
                    let r: &int = a;
                    let x: ?&int = r;
                    let y: ?&int = b;
                    x != y && r == a && x == x
                 }",),
            Data::Int(1)
        );
    }

    #[test]
    fn scoped_elements_write_through_and_release_at_block_exit() {
        assert_eq!(
            run("fn entry() -> int {
                    let mut items = [1, 2];
                    {
                        let first = refmut(items[0]);
                        let other = refmut(items[0]);
                        *first = 7;
                        *other += 1;
                    };
                    items.push(3);
                    items[0] + items.len()
                 }",),
            Data::Int(11)
        );
    }

    #[test]
    fn alias_growth_and_parent_replacement_trap_with_live_element_views() {
        for source in [
            "fn entry() { let mut items = [1]; let alias = &items; let v = ref(items[0]); alias.push(2); }",
            "struct Holder(pub items: array<int>); fn entry() { let mut holder = Holder([1]); let v = ref(holder.items[0]); holder = Holder([2]); }",
        ] {
            let error = crate::run(compile(source).unwrap(), "entry").unwrap_err();
            assert!(error.to_string().contains("scoped element view"), "{error}");
        }
    }
}
