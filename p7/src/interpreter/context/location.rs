use super::data::MapKey;
use super::{Context, ContextResult, Data};
use crate::errors::RuntimeError;
use std::{
    cell::RefCell,
    hash::{Hash, Hasher},
    rc::Rc,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum FieldProjection {
    Field { index: u32, field_count: u32 },
    Array(usize),
    Map(MapKey),
}

#[derive(Debug)]
pub(crate) struct ElementGuard {
    owner: ManagedLocation,
    snapshot: Data,
}

/// A location is resolved through its owner on every access, never through a
/// cached struct index or an address into frame storage.
#[derive(Debug, Clone)]
pub struct ManagedLocation {
    pub(crate) runtime_id: u64,
    pub(crate) owner: u32,
    pub(crate) generation: u32,
    pub(crate) fields: Vec<FieldProjection>,
    guards: Vec<Rc<RefCell<ElementGuard>>>,
    pub(crate) retainable: bool,
}

impl PartialEq for ManagedLocation {
    fn eq(&self, other: &Self) -> bool {
        self.runtime_id == other.runtime_id
            && self.owner == other.owner
            && self.generation == other.generation
            && self.fields == other.fields
    }
}
impl Eq for ManagedLocation {}
impl Hash for ManagedLocation {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.runtime_id.hash(state);
        self.owner.hash(state);
        self.generation.hash(state);
        self.fields.hash(state);
    }
}

impl Context {
    pub(crate) fn allocate_location(&mut self, value: Data) -> ManagedLocation {
        let (owner, generation) = self.box_heap.alloc(value);
        self.record_box_allocation();
        ManagedLocation {
            runtime_id: self.instance_id(),
            owner,
            generation,
            fields: Vec::new(),
            guards: Vec::new(),
            retainable: true,
        }
    }

    fn validate_location(&self, location: &ManagedLocation) -> ContextResult<()> {
        if location.runtime_id != self.instance_id() {
            return Err(RuntimeError::Other(
                "Managed reference belongs to a different runtime".into(),
            ));
        }
        self.box_heap.get(location.owner, location.generation)?;
        Ok(())
    }

    pub(crate) fn read_location(&self, location: &ManagedLocation) -> ContextResult<&Data> {
        self.validate_location(location)?;
        for token in &location.guards {
            let guard = token.borrow();
            let current = self.read_location(&guard.owner)?;
            let valid = match (current, &guard.snapshot) {
                (Data::Array(a), Data::Array(b)) => Rc::ptr_eq(a, b),
                (Data::Map(a), Data::Map(b)) => Rc::ptr_eq(a, b),
                _ => false,
            };
            if !valid {
                return Err(RuntimeError::Other(
                    "Scoped collection view was invalidated".into(),
                ));
            }
        }
        let mut value = self.box_heap.get(location.owner, location.generation)?;
        for field in &location.fields {
            match field {
                FieldProjection::Array(index) => {
                    let Data::Array(elements) = value else {
                        return Err(RuntimeError::Other(
                            "Scoped projection requires an array".into(),
                        ));
                    };
                    value = elements.get(*index).ok_or_else(|| {
                        RuntimeError::Other("Scoped array index out of bounds".into())
                    })?;
                }
                FieldProjection::Map(key) => {
                    let Data::Map(entries) = value else {
                        return Err(RuntimeError::Other(
                            "Scoped projection requires a map".into(),
                        ));
                    };
                    value = entries.get_key(key).ok_or_else(|| {
                        RuntimeError::Other("Scoped map entry no longer exists".into())
                    })?;
                }
                FieldProjection::Field { index, field_count } => {
                    let Data::StructRef(idx) = value else {
                        return Err(RuntimeError::Other(
                            "Managed field projection requires a struct".into(),
                        ));
                    };
                    let structure = self.heap.get(*idx as usize).ok_or_else(|| {
                        RuntimeError::Other("Managed field projection has an invalid struct".into())
                    })?;
                    if structure.fields.len() != *field_count as usize {
                        return Err(RuntimeError::Other(
                            "Managed field projection has an incompatible layout".into(),
                        ));
                    }
                    value = structure.fields.get(*index as usize).ok_or_else(|| {
                        RuntimeError::Other("Managed field projection is out of bounds".into())
                    })?;
                }
            }
        }
        Ok(value)
    }

    pub(crate) fn project_location(
        &self,
        mut location: ManagedLocation,
        index: u32,
    ) -> ContextResult<ManagedLocation> {
        let Data::StructRef(idx) = self.read_location(&location)? else {
            return Err(RuntimeError::Other(
                "Only fixed-layout struct fields support persistent projections".into(),
            ));
        };
        let structure = self.heap.get(*idx as usize).ok_or_else(|| {
            RuntimeError::Other("Managed field projection has an invalid struct".into())
        })?;
        if index as usize >= structure.fields.len() {
            return Err(RuntimeError::Other(
                "Managed field projection is out of bounds".into(),
            ));
        }
        location.fields.push(FieldProjection::Field {
            index,
            field_count: structure.fields.len() as u32,
        });
        Ok(location)
    }

    pub(crate) fn write_location(
        &mut self,
        location: &ManagedLocation,
        value: Data,
    ) -> ContextResult<()> {
        self.write_location_impl(location, value, true)
    }

    fn write_location_impl(
        &mut self,
        location: &ManagedLocation,
        value: Data,
        check_guards: bool,
    ) -> ContextResult<()> {
        self.validate_location(location)?;
        self.read_location(location)?;
        if check_guards {
            self.check_location_write(location)?;
        }
        if let Some((field, parents)) = location.fields.split_last() {
            let parent = ManagedLocation {
                fields: parents.to_vec(),
                ..location.clone()
            };
            match field {
                FieldProjection::Array(index) => {
                    let Data::Array(mut elements) = self.read_location(&parent)?.clone() else {
                        return Err(RuntimeError::Other(
                            "Scoped projection requires an array".into(),
                        ));
                    };
                    *Rc::make_mut(&mut elements).get_mut(*index).ok_or_else(|| {
                        RuntimeError::Other("Scoped array index out of bounds".into())
                    })? = value;
                    self.write_location_impl(&parent, Data::Array(elements), false)?;
                    self.refresh_collection_guards(&parent)?;
                }
                FieldProjection::Map(key) => {
                    let Data::Map(mut entries) = self.read_location(&parent)?.clone() else {
                        return Err(RuntimeError::Other(
                            "Scoped projection requires a map".into(),
                        ));
                    };
                    *Rc::make_mut(&mut entries).get_key_mut(key).ok_or_else(|| {
                        RuntimeError::Other("Scoped map entry no longer exists".into())
                    })? = value;
                    self.write_location_impl(&parent, Data::Map(entries), false)?;
                    self.refresh_collection_guards(&parent)?;
                }
                FieldProjection::Field { index, field_count } => {
                    let Data::StructRef(idx) = self.read_location(&parent)? else {
                        return Err(RuntimeError::Other(
                            "Managed field projection requires a struct".into(),
                        ));
                    };
                    let idx = *idx as usize;
                    let structure = self.heap.get_mut(idx).ok_or_else(|| {
                        RuntimeError::Other("Managed field projection has an invalid struct".into())
                    })?;
                    if structure.fields.len() != *field_count as usize {
                        return Err(RuntimeError::Other(
                            "Managed field projection has an incompatible layout".into(),
                        ));
                    }
                    let target = structure.fields.get_mut(*index as usize).ok_or_else(|| {
                        RuntimeError::Other("Managed field projection is out of bounds".into())
                    })?;
                    *target = value;
                }
            }
        } else {
            *self.box_heap.get_mut(location.owner, location.generation)? = value;
        }
        Ok(())
    }

    fn location_contains(parent: &ManagedLocation, child: &ManagedLocation) -> bool {
        parent.runtime_id == child.runtime_id
            && parent.owner == child.owner
            && parent.generation == child.generation
            && child.fields.starts_with(&parent.fields)
    }

    pub(crate) fn check_location_write(&mut self, location: &ManagedLocation) -> ContextResult<()> {
        self.collection_guards
            .retain(|guard| guard.strong_count() != 0);
        for guard in self
            .collection_guards
            .iter()
            .filter_map(std::rc::Weak::upgrade)
        {
            if Self::location_contains(location, &guard.borrow().owner) {
                return Err(RuntimeError::Other(
                    "Cannot replace or resize a collection while a scoped element view is live"
                        .into(),
                ));
            }
        }
        Ok(())
    }

    fn refresh_collection_guards(&self, location: &ManagedLocation) -> ContextResult<()> {
        let mut tokens: Vec<_> = self
            .collection_guards
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect();
        tokens.sort_by_key(|token| token.borrow().owner.fields.len());
        for token in tokens {
            let owner = token.borrow().owner.clone();
            if Self::location_contains(&owner, location) {
                token.borrow_mut().snapshot = self.read_location(&owner)?.clone();
            }
        }
        Ok(())
    }

    pub(crate) fn project_element(
        &mut self,
        mut location: ManagedLocation,
        index: Data,
    ) -> ContextResult<ManagedLocation> {
        self.collection_guards
            .retain(|guard| guard.strong_count() != 0);
        let snapshot = self.read_location(&location)?.clone();
        let projection = match &snapshot {
            Data::Array(elements) => match index {
                Data::Int(index) if index >= 0 && (index as usize) < elements.len() => {
                    FieldProjection::Array(index as usize)
                }
                _ => {
                    return Err(RuntimeError::Other(
                        "Scoped array index out of bounds".into(),
                    ));
                }
            },
            Data::Map(entries) => {
                let key = MapKey::try_from_data(&index)?;
                if entries.get_key(&key).is_none() {
                    return Err(RuntimeError::Other(
                        "Scoped map entry does not exist".into(),
                    ));
                }
                FieldProjection::Map(key)
            }
            _ => {
                return Err(RuntimeError::Other(
                    "Scoped element projection requires a collection".into(),
                ));
            }
        };
        let token = Rc::new(RefCell::new(ElementGuard {
            owner: location.clone(),
            snapshot,
        }));
        self.collection_guards.push(Rc::downgrade(&token));
        location.fields.push(projection);
        location.guards.push(token);
        location.retainable = false;
        Ok(location)
    }

    pub(crate) fn mutate_location<R>(
        &mut self,
        value: Data,
        operation: impl FnOnce(&mut Data) -> ContextResult<R>,
    ) -> ContextResult<R> {
        let location = self.location_from_data(value)?;
        self.check_location_write(&location)?;
        if location.fields.is_empty() {
            return operation(self.box_heap.get_mut(location.owner, location.generation)?);
        }
        let mut contents = self.read_location(&location)?.clone();
        let result = operation(&mut contents)?;
        self.write_location(&location, contents)?;
        Ok(result)
    }

    pub(crate) fn location_is_scoped(location: &ManagedLocation) -> bool {
        !location.retainable || !location.guards.is_empty()
    }

    pub(crate) fn validate_reference_graph(
        &self,
        value: &Data,
        allow_scoped: bool,
    ) -> ContextResult<()> {
        let mut pending = vec![value];
        let mut cells = std::collections::HashSet::new();
        let mut structures = std::collections::HashSet::new();
        while let Some(value) = pending.pop() {
            match value {
                Data::ManagedReference { location, .. } => {
                    let referent = self.read_location(location)?;
                    if location.retainable && matches!(referent, Data::Foreign { owned: false, .. })
                    {
                        return Err(RuntimeError::Other(
                            "Retained foreign references require an owned foreign lifetime".into(),
                        ));
                    }
                    if !allow_scoped && Self::location_is_scoped(location) {
                        return Err(RuntimeError::Other(
                            "Native results cannot retain non-escapable scoped views".into(),
                        ));
                    }
                    if cells.insert((location.owner, location.generation)) {
                        pending.push(self.box_heap.get(location.owner, location.generation)?);
                    }
                }
                Data::BoxRef { idx, generation }
                | Data::ProtoBoxRef {
                    box_idx: idx,
                    generation,
                    ..
                } => {
                    if cells.insert((*idx, *generation)) {
                        pending.push(self.box_heap.get(*idx, *generation)?);
                    }
                }
                Data::ProtoRefRef { .. } if !allow_scoped => {
                    return Err(RuntimeError::Other(
                        "Cannot retain a non-escapable borrowed protocol view".into(),
                    ));
                }
                Data::StructRef(index) | Data::ProtoRefRef { ref_idx: index, .. } => {
                    if structures.insert(*index) {
                        let structure = self.heap.get(*index as usize).ok_or_else(|| {
                            RuntimeError::Other("Invalid native struct reference".into())
                        })?;
                        pending.extend(&structure.fields);
                    }
                }
                Data::Some(value) => pending.push(value),
                Data::Array(values) | Data::Tuple(values) => pending.extend(values.iter()),
                Data::Map(values) => {
                    for entry in values.entries() {
                        pending.extend([entry.key(), entry.value()]);
                    }
                }
                Data::Closure { captures, .. } => pending.extend(captures.iter()),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn address_local(&mut self, index: u32) -> ContextResult<ManagedLocation> {
        if let Some(location) = self
            .stack_frame()?
            .local_locations
            .get(index as usize)
            .and_then(Option::as_ref)
        {
            return Ok(location.clone());
        }
        let value = self
            .stack_frame()?
            .locals
            .get(index as usize)
            .cloned()
            .ok_or_else(|| RuntimeError::VariableNotFound(format!("local index {index}")))?;
        let location = self.allocate_location(value);
        let frame = self.stack_frame_mut()?;
        if frame.local_locations.len() <= index as usize {
            frame.local_locations.resize(index as usize + 1, None);
        }
        frame.local_locations[index as usize] = Some(location.clone());
        // The cell is authoritative; do not retain its old contents as a
        // second, stale GC root in frame storage.
        self.stack_frame_mut()?.locals[index as usize] = Data::Null;
        Ok(location)
    }

    pub(crate) fn address_parameter(&mut self, index: u32) -> ContextResult<ManagedLocation> {
        if let Some(location) = self
            .stack_frame()?
            .parameter_locations
            .get(index as usize)
            .and_then(Option::as_ref)
        {
            return Ok(location.clone());
        }
        let value = self
            .stack_frame()?
            .params
            .get(index as usize)
            .cloned()
            .ok_or_else(|| RuntimeError::VariableNotFound(format!("parameter index {index}")))?;
        let location = self.allocate_location(value);
        let frame = self.stack_frame_mut()?;
        if frame.parameter_locations.len() <= index as usize {
            frame.parameter_locations.resize(index as usize + 1, None);
        }
        frame.parameter_locations[index as usize] = Some(location.clone());
        self.stack_frame_mut()?.params[index as usize] = Data::Null;
        Ok(location)
    }

    pub(crate) fn location_from_data(&self, value: Data) -> ContextResult<ManagedLocation> {
        let location = match value {
            Data::ManagedReference { location, .. } => location,
            Data::BoxRef { idx, generation }
            | Data::ProtoBoxRef {
                box_idx: idx,
                generation,
                ..
            } => ManagedLocation {
                runtime_id: self.instance_id(),
                owner: idx,
                generation,
                fields: Vec::new(),
                guards: Vec::new(),
                retainable: true,
            },
            _ => return Err(RuntimeError::Other("Expected a managed location".into())),
        };
        self.validate_location(&location)?;
        Ok(location)
    }

    pub(crate) fn validate_managed_receiver(
        &self,
        location: &ManagedLocation,
    ) -> ContextResult<()> {
        if !matches!(self.read_location(location)?, Data::StructRef(_)) {
            return Err(RuntimeError::Other(
                "Managed protocol receiver must contain a struct".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{Module, builder::ByteCodeBuilder};
    use crate::interpreter::context::Struct;
    use crate::semantic::SymbolKind;

    fn reference(location: ManagedLocation) -> Data {
        Data::ManagedReference {
            location,
            dispatch: None,
        }
    }

    fn execute(builder: ByteCodeBuilder, params: Vec<Data>) -> (Context, Data) {
        let mut module = crate::compile("fn entry(value: int) -> int { value }".into()).unwrap();
        module.instructions = builder.get_bytecode();
        for symbol in &mut module.symbols {
            if symbol.name == "entry"
                && let SymbolKind::Function { address, .. } = &mut symbol.kind
            {
                *address = 0;
            }
        }
        let module = Module::from_bytes(&module.to_bytes()).unwrap();
        let mut context = Context::new();
        context.load_module(module);
        context.push_function("entry", params);
        context.resume().unwrap();
        let result = context.stack[0].stack.pop().unwrap();
        (context, result)
    }

    #[test]
    fn equality_keeps_existing_numeric_bytecode_promotion() {
        let mut code = ByteCodeBuilder::new();
        code.ldi(1);
        code.ldf(1.0);
        code.eq();
        code.ret();
        let (_, result) = execute(code, vec![Data::Int(0)]);
        assert_eq!(result, Data::Int(1));
    }

    #[test]
    fn bytecode_direct_and_indirect_access_use_the_same_slot() {
        let mut code = ByteCodeBuilder::new();
        code.ldi(1);
        code.initvar(0);
        code.address_local(0);
        code.initvar(1);
        code.ldi(2);
        code.stvar(0);
        code.ldvar(1);
        code.location_load();
        code.ldvar(1);
        code.ldi(40);
        code.location_store();
        code.ldvar(0);
        code.addi();
        code.ret();
        let (_, result) = execute(code, vec![Data::Int(0)]);
        assert_eq!(result, Data::Int(42));
    }

    #[test]
    fn bytecode_fresh_bindings_do_not_reuse_exposed_identity() {
        let mut code = ByteCodeBuilder::new();
        code.ldi(1);
        code.initvar(0);
        code.address_local(0);
        code.ldi(2);
        code.initvar(0);
        code.address_local(0);
        code.eq();
        code.ret();
        let (_, result) = execute(code, vec![Data::Int(0)]);
        assert_eq!(result, Data::Int(0));
    }

    #[test]
    fn bytecode_parameter_location_survives_creator_and_gc() {
        let mut code = ByteCodeBuilder::new();
        code.address_parameter(0);
        code.ret();
        let (mut context, value) = execute(code, vec![Data::Int(42)]);
        let root = context.add_external_root(value.clone());
        context.collect_garbage().unwrap();
        let location = context.location_from_data(value).unwrap();
        assert_eq!(context.read_location(&location).unwrap(), &Data::Int(42));
        context.remove_external_root(root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0);
    }

    #[test]
    fn bytecode_field_projection_survives_parent_replacement_and_automatic_gc() {
        let mut code = ByteCodeBuilder::new();
        code.ldi(1);
        code.newstruct(1);
        code.initvar(0);
        code.address_local(0);
        code.project_field(0);
        code.initvar(1);
        code.ldi(42);
        code.newstruct(1);
        code.stvar(0);
        for _ in 0..110 {
            code.ldi(0);
            code.box_alloc();
            code.pop();
        }
        code.ldvar(1);
        code.location_load();
        code.ret();
        let (_, result) = execute(code, vec![Data::Int(0)]);
        assert_eq!(result, Data::Int(42));
    }

    #[test]
    fn bytecode_box_conversion_retains_original_identity() {
        let mut code = ByteCodeBuilder::new();
        code.ldi(42);
        code.box_alloc();
        code.dup();
        code.box_to_reference();
        code.initvar(0);
        code.box_to_reference();
        code.ldvar(0);
        code.eq();
        code.ret();
        let (_, result) = execute(code, vec![Data::Int(0)]);
        assert_eq!(result, Data::Int(1));
    }

    #[test]
    fn repeated_addresses_and_direct_replacement_share_one_cell() {
        let mut context = Context::new();
        context.stack[0].locals.push(Data::Int(1));
        let first = context.address_local(0).unwrap();
        assert_eq!(first, context.address_local(0).unwrap());
        context.write_location(&first, Data::Int(42)).unwrap();
        assert_eq!(context.read_location(&first).unwrap(), &Data::Int(42));
        assert_eq!(context.box_heap.live_count(), 1);
        context.stack[0].stack.push(reference(first.clone()));
        context.stack[0].locals.clear();
        context.stack[0].local_locations.clear();
        context.collect_garbage().unwrap();
        assert_eq!(context.read_location(&first).unwrap(), &Data::Int(42));
    }

    #[test]
    fn field_projection_follows_parent_replacement_after_frame_exit() {
        let mut context = Context::new();
        context.heap.push(Struct {
            fields: vec![Data::Int(1)],
        });
        context.stack[0].locals.push(Data::StructRef(0));
        let owner = context.address_local(0).unwrap();
        let field = context.project_location(owner.clone(), 0).unwrap();
        assert_eq!(field, context.project_location(owner.clone(), 0).unwrap());
        context.heap.push(Struct {
            fields: vec![Data::Int(2)],
        });
        context.write_location(&owner, Data::StructRef(1)).unwrap();
        let root = context.add_external_root(reference(field.clone()));
        context.stack.clear();
        context.collect_garbage().unwrap();
        assert_eq!(context.read_location(&field).unwrap(), &Data::Int(2));
        context.write_location(&field, Data::Int(42)).unwrap();
        assert_eq!(context.heap[1].fields[0], Data::Int(42));
        assert_eq!(context.heap[0].fields[0], Data::Int(1));
        context.remove_external_root(root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0);
    }

    #[test]
    fn locations_reject_other_runtimes_and_recycled_owners() {
        let mut context = Context::new();
        let location = context.allocate_location(Data::Int(1));
        let other = Context::new();
        assert!(
            other
                .read_location(&location)
                .unwrap_err()
                .to_string()
                .contains("different runtime")
        );
        context.box_heap.free(location.owner);
        context.allocate_location(Data::Int(2));
        assert!(matches!(
            context.read_location(&location),
            Err(RuntimeError::StaleBoxHandle { .. })
        ));
    }

    #[test]
    fn managed_cell_cycles_are_collectible() {
        let mut context = Context::new();
        let first = context.allocate_location(Data::Null);
        let second = context.allocate_location(reference(first.clone()));
        context.write_location(&first, reference(second)).unwrap();
        let root = context.add_external_root(reference(first));
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 2);
        context.remove_external_root(root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0);
    }

    #[test]
    fn copying_addressed_values_isolates_storage_and_preserves_owned_handles() {
        let mut context = Context::new();
        let shared = context.allocate_location(Data::Int(2));
        context.heap.push(Struct {
            fields: vec![Data::Int(1), reference(shared)],
        });
        let owner = context.allocate_location(Data::StructRef(0));
        let field = context.project_location(owner.clone(), 0).unwrap();
        let source_root = context.add_external_root(reference(field.clone()));
        let value = context.read_location(&owner).unwrap().clone();
        let copied = context.copy_value(value).unwrap();
        let Data::StructRef(index) = copied else {
            panic!("expected copied struct");
        };
        context.heap[index as usize].fields[0] = Data::Int(7);
        assert_eq!(context.read_location(&field).unwrap(), &Data::Int(1));
        assert_eq!(
            context.heap[index as usize].fields[1],
            context.heap[0].fields[1]
        );
        let copy_root = context.add_external_root(copied);
        context.remove_external_root(source_root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 1);
        context.remove_external_root(copy_root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0);
    }

    #[test]
    fn value_copy_and_collection_equality_terminate_on_struct_cycles() {
        let mut context = Context::new();
        context.heap.push(Struct {
            fields: vec![Data::StructRef(0), Data::Int(1)],
        });
        let original = Data::StructRef(0);
        let copy = context.copy_value(original.clone()).unwrap();
        let Data::StructRef(index) = copy else {
            panic!("expected copied struct");
        };
        assert_ne!(index, 0);
        assert_eq!(context.heap[index as usize].fields[0], copy);
        assert!(context.values_equal(&original, &copy).unwrap());
        context.heap[index as usize].fields[1] = Data::Int(2);
        assert!(!context.values_equal(&original, &copy).unwrap());
    }
}
