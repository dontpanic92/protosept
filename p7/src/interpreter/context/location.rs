use super::{Context, ContextResult, Data};
use crate::errors::RuntimeError;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldProjection {
    pub index: u32,
    pub field_count: u32,
}

/// A location is resolved through its owner on every access, never through a
/// cached struct index or an address into frame storage.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ManagedLocation {
    pub(crate) runtime_id: u64,
    pub(crate) owner: u32,
    pub(crate) generation: u32,
    pub(crate) fields: Vec<FieldProjection>,
}

impl Context {
    pub(crate) fn allocate_location(&mut self, value: Data) -> ManagedLocation {
        let (owner, generation) = self.box_heap.alloc(value);
        self.allocation_count += 1;
        ManagedLocation {
            runtime_id: self.instance_id(),
            owner,
            generation,
            fields: Vec::new(),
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
        let mut value = self.box_heap.get(location.owner, location.generation)?;
        for field in &location.fields {
            let Data::StructRef(idx) = value else {
                return Err(RuntimeError::Other(
                    "Managed field projection requires a struct".into(),
                ));
            };
            let structure = self.heap.get(*idx as usize).ok_or_else(|| {
                RuntimeError::Other("Managed field projection has an invalid struct".into())
            })?;
            if structure.fields.len() != field.field_count as usize {
                return Err(RuntimeError::Other(
                    "Managed field projection has an incompatible layout".into(),
                ));
            }
            value = structure.fields.get(field.index as usize).ok_or_else(|| {
                RuntimeError::Other("Managed field projection is out of bounds".into())
            })?;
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
        location.fields.push(FieldProjection {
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
        self.validate_location(location)?;
        if let Some((field, parents)) = location.fields.split_last() {
            let parent = ManagedLocation {
                fields: parents.to_vec(),
                ..location.clone()
            };
            let Data::StructRef(idx) = self.read_location(&parent)? else {
                return Err(RuntimeError::Other(
                    "Managed field projection requires a struct".into(),
                ));
            };
            let idx = *idx as usize;
            let structure = self.heap.get_mut(idx).ok_or_else(|| {
                RuntimeError::Other("Managed field projection has an invalid struct".into())
            })?;
            if structure.fields.len() != field.field_count as usize {
                return Err(RuntimeError::Other(
                    "Managed field projection has an incompatible layout".into(),
                ));
            }
            let target = structure
                .fields
                .get_mut(field.index as usize)
                .ok_or_else(|| {
                    RuntimeError::Other("Managed field projection is out of bounds".into())
                })?;
            *target = value;
        } else {
            *self.box_heap.get_mut(location.owner, location.generation)? = value;
        }
        Ok(())
    }

    pub(crate) fn address_local(&mut self, index: u32) -> ContextResult<ManagedLocation> {
        if let Some(location) = self.stack_frame()?.local_locations.get(&index) {
            return Ok(location.clone());
        }
        let value = self
            .stack_frame()?
            .locals
            .get(index as usize)
            .cloned()
            .ok_or_else(|| RuntimeError::VariableNotFound(format!("local index {index}")))?;
        let location = self.allocate_location(value);
        self.stack_frame_mut()?
            .local_locations
            .insert(index, location.clone());
        // The cell is authoritative; do not retain its old contents as a
        // second, stale GC root in frame storage.
        self.stack_frame_mut()?.locals[index as usize] = Data::Null;
        Ok(location)
    }

    pub(crate) fn address_parameter(&mut self, index: u32) -> ContextResult<ManagedLocation> {
        if let Some(location) = self.stack_frame()?.parameter_locations.get(&index) {
            return Ok(location.clone());
        }
        let value = self
            .stack_frame()?
            .params
            .get(index as usize)
            .cloned()
            .ok_or_else(|| RuntimeError::VariableNotFound(format!("parameter index {index}")))?;
        let location = self.allocate_location(value);
        self.stack_frame_mut()?
            .parameter_locations
            .insert(index, location.clone());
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
