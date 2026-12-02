use super::{Context, ContextResult, Data, StackFrame};
use crate::errors::RuntimeError;
use crate::semantic::{SymbolKind, Type, TypeDefinition};

/// Current payload of a retainable protocol value, resolved through its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolValue {
    Foreign {
        type_tag: String,
        handle: i64,
    },
    Script {
        concrete_type_id: u32,
        origin_module_idx: u32,
        foreign_type_tags: Vec<String>,
    },
}

impl Context {
    /// Invoke a script or foreign protocol method on the original retained
    /// value. Foreign dispatch uses the existing stack metadata convention.
    pub fn call_proto_method(
        &mut self,
        receiver: Data,
        method_name: &str,
        args: Vec<Data>,
    ) -> ContextResult<Option<Data>> {
        self.retain_reference(&receiver)?;
        let (module_idx, symbol_id) = self.resolve_proto_method(&receiver, method_name)?;
        let kind = self.modules[module_idx].symbols[symbol_id as usize]
            .kind
            .clone();
        if let SymbolKind::HostMethod {
            dispatcher_name,
            method_name,
            type_tag,
            param_count,
            vtable_slot,
            return_ty,
            return_kind,
            ..
        } = kind
        {
            if args.len() + 1 != param_count as usize {
                return Err(RuntimeError::Other(format!(
                    "Method '{method_name}' expects {} argument(s), got {}",
                    param_count.saturating_sub(1),
                    args.len()
                )));
            }
            for value in &args {
                self.validate_reference_graph(value, true)?;
            }
            let dispatcher = self
                .host_functions
                .get(dispatcher_name.as_str())
                .cloned()
                .ok_or_else(|| {
                    RuntimeError::Other(format!(
                        "Host dispatcher '{dispatcher_name}' not registered"
                    ))
                })?;
            let (receiver_type, result_type) = self.modules[module_idx]
                .types
                .iter()
                .find_map(|definition| {
                    let TypeDefinition::Proto(proto) = definition else {
                        return None;
                    };
                    if proto.foreign_type_tag.as_ref() != Some(&type_tag) {
                        return None;
                    }
                    proto
                        .methods
                        .iter()
                        .find(|(name, _, _)| name == &method_name)
                        .map(|(_, params, result)| (params.first().cloned(), result.clone()))
                })
                .ok_or_else(|| {
                    RuntimeError::Other("Foreign method return metadata not found".into())
                })?;
            if matches!(receiver_type, Some(Type::BoxType(_)))
                && !matches!(receiver, Data::BoxRef { .. } | Data::ProtoBoxRef { .. })
            {
                return Err(RuntimeError::Other(
                    "A box receiver requires an owned box handle".into(),
                ));
            }
            let mut frame = StackFrame::new();
            frame.module_idx = module_idx;
            frame.stack.push(receiver);
            frame.stack.extend(args);
            frame.stack.extend([
                super::encode_return_ty(&return_ty),
                Data::Int(vtable_slot as i64),
                Data::string(method_name.as_str()),
                Data::string(type_tag.as_str()),
            ]);
            let depth = self.stack.len();
            self.stack.push(frame);
            let result = dispatcher(self).and_then(|()| {
                let expected =
                    usize::from(!matches!(return_kind, crate::semantic::ReturnKind::Void));
                let stack = &mut self.stack_frame_mut()?.stack;
                if stack.len() != expected {
                    return Err(RuntimeError::Other(format!(
                        "Host dispatcher '{dispatcher_name}' left {} value(s), expected {expected}",
                        stack.len()
                    )));
                }
                let result = stack.pop();
                let result = match (result, &result_type) {
                    (Some(value), Some(ty)) => Some(self.normalize_retained_value(value, ty)?),
                    (value, _) => value,
                };
                if let Some(value) = &result {
                    self.validate_reference_graph(value, false)?;
                }
                Ok(result)
            });
            self.stack.truncate(depth);
            let result = result?;
            if let Some(value) = &result {
                self.root_host_temporary(value);
            }
            Ok(result)
        } else {
            let stack_len = self.stack_frame()?.stack.len();
            self.push_proto_method(receiver, method_name, args)?;
            self.resume()?;
            let result = if self.stack_frame()?.stack.len() > stack_len {
                self.stack_frame_mut()?.stack.pop()
            } else {
                None
            };
            if let Some(value) = &result {
                self.validate_reference_graph(value, false)?;
            }
            if let Some(value) = &result {
                self.root_host_temporary(value);
            }
            Ok(result)
        }
    }

    fn normalize_retained_value(&self, value: Data, ty: &Type) -> ContextResult<Data> {
        match (value, ty) {
            (value, Type::RetainedReference(_)) => self.retain_reference(&value),
            (Data::Some(value), Type::Nullable(inner)) => Ok(Data::some(
                self.normalize_retained_value(value.as_ref().clone(), inner)?,
            )),
            (value, _) => Ok(value),
        }
    }

    /// Retain the exact value after validating all managed owners and views.
    /// Available inside native callbacks as well as between script calls.
    pub fn root_value(&mut self, value: Data) -> ContextResult<crate::embedding::RootedValue> {
        self.validate_reference_graph(&value, false)?;
        Ok(self.root_value_unchecked(value))
    }

    pub(crate) fn root_value_unchecked(&mut self, value: Data) -> crate::embedding::RootedValue {
        self.flush_released_roots();
        let index = self.add_external_root(value);
        crate::embedding::RootedValue::new(self.instance_id(), index, &self.released_roots)
    }

    pub(crate) fn flush_released_roots(&mut self) {
        let released = std::mem::take(&mut *self.released_roots.borrow_mut());
        for index in released {
            self.remove_external_root(index);
        }
    }

    /// Reduce an owned box to a retained reference, or validate an existing one.
    /// No target allocation or copy occurs; projections and dispatch survive.
    pub fn retain_reference(&self, value: &Data) -> ContextResult<Data> {
        let dispatch = match value {
            Data::ProtoBoxRef {
                concrete_type_id,
                origin_module_idx,
                ..
            } => Some((*concrete_type_id, *origin_module_idx)),
            Data::ManagedReference { dispatch, .. } => *dispatch,
            _ => None,
        };
        let location = self.location_from_data(value.clone())?;
        if Self::location_is_scoped(&location) {
            return Err(RuntimeError::Other(
                "Cannot upgrade a scoped view to a retained reference".into(),
            ));
        }
        let reference = Data::ManagedReference { location, dispatch };
        self.validate_reference_graph(&reference, false)?;
        Ok(reference)
    }

    /// Inspect a protocol value without taking a snapshot of its referent.
    /// Call again for every host use; do not cache a foreign handle for `&P`.
    pub fn inspect_protocol_value(&self, value: &Data) -> ContextResult<ProtocolValue> {
        let reference = self.retain_reference(value)?;
        let Data::ManagedReference { location, dispatch } = &reference else {
            unreachable!();
        };
        match self.read_location(location)? {
            Data::Foreign { type_tag, .. } => Ok(ProtocolValue::Foreign {
                type_tag: type_tag.clone(),
                handle: self.foreign_handle(&reference, type_tag)?,
            }),
            Data::StructRef(_) => {
                let (concrete_type_id, origin_module_idx) = dispatch.ok_or_else(|| {
                    RuntimeError::Other("Expected packaged protocol dispatch metadata".into())
                })?;
                if !matches!(
                    self.modules
                        .get(origin_module_idx as usize)
                        .and_then(|module| module.types.get(concrete_type_id as usize)),
                    Some(TypeDefinition::Struct(_))
                ) {
                    return Err(RuntimeError::Other(
                        "Invalid protocol dispatch metadata".into(),
                    ));
                }
                Ok(ProtocolValue::Script {
                    concrete_type_id,
                    origin_module_idx,
                    foreign_type_tags: self
                        .struct_foreign_proto_tags(origin_module_idx as usize, concrete_type_id)
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                })
            }
            _ => Err(RuntimeError::Other(
                "Expected a protocol-bearing reference".into(),
            )),
        }
    }

    /// Number of explicit arguments, excluding self, for a foreign slot.
    /// Slots are declaration indices, before any host-specific vtable prefix.
    pub fn foreign_method_argument_count(
        &self,
        type_tag: &str,
        vtable_slot: u32,
    ) -> ContextResult<usize> {
        let mut count = None;
        for module in &self.modules {
            for symbol in &module.symbols {
                if let SymbolKind::HostMethod {
                    type_tag: tag,
                    vtable_slot: slot,
                    param_count,
                    ..
                } = &symbol.kind
                    && tag.as_str() == type_tag
                    && *slot == vtable_slot
                {
                    let arguments = param_count.checked_sub(1).ok_or_else(|| {
                        RuntimeError::Other("Foreign method is missing its receiver".into())
                    })? as usize;
                    if count.is_some_and(|previous| previous != arguments) {
                        return Err(RuntimeError::Other(format!(
                            "Conflicting foreign method metadata for '{type_tag}' slot {vtable_slot}"
                        )));
                    }
                    count = Some(arguments);
                }
            }
        }
        count.ok_or_else(|| {
            RuntimeError::Other(format!(
                "Foreign method metadata not found for '{type_tag}' slot {vtable_slot}"
            ))
        })
    }

    /// Declared foreign protocol tags for direct (possibly nullable) arguments.
    /// Non-protocol arguments have no tag; self is excluded.
    pub fn foreign_method_argument_tags(
        &self,
        type_tag: &str,
        vtable_slot: u32,
    ) -> ContextResult<Vec<Option<String>>> {
        Ok(self
            .foreign_method_argument_kinds_cached(type_tag, vtable_slot)?
            .iter()
            .map(|kind| match kind {
                super::ForeignArgumentKind::Value(tag) => tag.clone(),
                super::ForeignArgumentKind::IntArray | super::ForeignArgumentKind::FloatArray => {
                    None
                }
            })
            .collect())
    }

    pub fn foreign_method_argument_tags_cached(
        &self,
        type_tag: &str,
        vtable_slot: u32,
    ) -> ContextResult<std::rc::Rc<[Option<String>]>> {
        Ok(self
            .foreign_method_argument_kinds_cached(type_tag, vtable_slot)?
            .iter()
            .map(|kind| match kind {
                super::ForeignArgumentKind::Value(tag) => tag.clone(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .into())
    }

    pub fn foreign_method_argument_kinds_cached(
        &self,
        type_tag: &str,
        vtable_slot: u32,
    ) -> ContextResult<std::rc::Rc<[super::ForeignArgumentKind]>> {
        if let Some(metadata) = self
            .foreign_argument_metadata
            .borrow()
            .get(type_tag)
            .and_then(|slots| slots.get(&vtable_slot))
            .cloned()
        {
            return Ok(metadata.kinds.clone());
        }

        fn protocol_tag(ty: &Type, types: &[TypeDefinition]) -> Option<String> {
            match ty {
                Type::BoxType(inner)
                | Type::RetainedReference(inner)
                | Type::Reference(inner)
                | Type::RefMut(inner)
                | Type::HandleType(inner)
                | Type::Nullable(inner) => protocol_tag(inner, types),
                Type::Proto(id) => match types.get(*id as usize) {
                    Some(TypeDefinition::Proto(proto)) => {
                        proto.foreign_type_tag.as_ref().map(ToString::to_string)
                    }
                    _ => None,
                },
                _ => None,
            }
        }
        fn kind(ty: &Type, types: &[TypeDefinition]) -> super::ForeignArgumentKind {
            let array = match ty {
                Type::Array(_) => ty,
                Type::BoxType(inner) => inner.as_ref(),
                _ => ty,
            };
            if let Type::Array(inner) = array {
                return match inner.as_ref() {
                    Type::Primitive(crate::semantic::PrimitiveType::Int) => {
                        super::ForeignArgumentKind::IntArray
                    }
                    Type::Primitive(crate::semantic::PrimitiveType::Float) => {
                        super::ForeignArgumentKind::FloatArray
                    }
                    _ => super::ForeignArgumentKind::Value(None),
                };
            }
            super::ForeignArgumentKind::Value(protocol_tag(ty, types))
        }

        let count = self.foreign_method_argument_count(type_tag, vtable_slot)?;
        let mut kinds = None;
        for module in &self.modules {
            for definition in &module.types {
                if let TypeDefinition::Proto(proto) = definition
                    && proto
                        .foreign_type_tag
                        .as_ref()
                        .is_some_and(|tag| tag.as_str() == type_tag)
                    && let Some((_, params, _)) = proto.methods.get(vtable_slot as usize)
                {
                    let current: Vec<_> = params
                        .iter()
                        .skip(1)
                        .map(|ty| kind(ty, &module.types))
                        .collect();
                    if current.len() != count
                        || kinds.as_ref().is_some_and(|kinds| kinds != &current)
                    {
                        return Err(RuntimeError::Other(format!(
                            "Conflicting foreign argument metadata for '{type_tag}' slot {vtable_slot}"
                        )));
                    }
                    kinds = Some(current);
                }
            }
        }
        let kinds = kinds.ok_or_else(|| {
            RuntimeError::Other(format!(
                "Foreign argument metadata not found for '{type_tag}' slot {vtable_slot}"
            ))
        })?;
        let kinds: std::rc::Rc<[super::ForeignArgumentKind]> = kinds.into();
        self.foreign_argument_metadata
            .borrow_mut()
            .entry(type_tag.to_string())
            .or_default()
            .insert(
                vtable_slot,
                std::rc::Rc::new(super::ForeignArgumentMetadata {
                    kinds: kinds.clone(),
                }),
            );
        Ok(kinds)
    }
}
