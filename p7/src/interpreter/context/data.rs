use crate::errors::RuntimeError;
use indexmap::IndexMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

pub type ContextResult<T> = std::result::Result<T, RuntimeError>;
pub type SharedStr = Rc<str>;
pub type SharedArray = Rc<Vec<Data>>;
pub type SharedTuple = Rc<Vec<Data>>;
pub type SharedMap = Rc<RuntimeMap>;
pub type SharedData = Rc<Data>;
pub type SharedCaptures = Rc<Vec<Data>>;

pub(crate) const SMALL_MAP_MAX_ENTRIES: usize = 8;

/// Compatibility host function called through the interpreter stack.
///
/// The reference-counted closure permits extensions to capture state. New
/// integrations should prefer `Context::register_native_function`, which
/// validates typed arguments and hides stack layout.
pub type HostFunction = Rc<dyn Fn(&mut super::Context) -> ContextResult<()>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MapKey {
    Int(i64),
    String(SharedStr),
    Null,
    Some(Box<MapKey>),
    Tuple(Vec<MapKey>),
    Exception(i64),
}

impl MapKey {
    pub(crate) fn try_from_data(data: &Data) -> ContextResult<Self> {
        match data {
            Data::Int(value) => Ok(MapKey::Int(*value)),
            Data::String(value) => Ok(MapKey::String(value.clone())),
            Data::Null => Ok(MapKey::Null),
            Data::Some(value) => Ok(MapKey::Some(Box::new(MapKey::try_from_data(value)?))),
            Data::Tuple(elements) => {
                let mut keys = Vec::with_capacity(elements.len());
                for element in elements.iter() {
                    keys.push(MapKey::try_from_data(element)?);
                }
                Ok(MapKey::Tuple(keys))
            }
            Data::Exception(value) => Ok(MapKey::Exception(*value)),
            Data::Float(_) => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: float".to_string(),
            )),
            Data::StructRef(_) => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: struct reference".to_string(),
            )),
            Data::BoxRef { .. } | Data::ProtoBoxRef { .. } | Data::ProtoRefRef { .. } => {
                Err(RuntimeError::Other(
                    "HashMap key type is not hashable at runtime: box/proto reference".to_string(),
                ))
            }
            Data::ManagedReference { .. } => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: managed reference".to_string(),
            )),
            Data::Array(_) => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: array".to_string(),
            )),
            Data::Closure { .. } => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: closure".to_string(),
            )),
            Data::Map(_) => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: map".to_string(),
            )),
            Data::Foreign { .. } => Err(RuntimeError::Other(
                "HashMap key type is not hashable at runtime: foreign value".to_string(),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MapEntry {
    key_hash: MapKey,
    key: Data,
    value: Data,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeMap {
    storage: RuntimeMapStorage,
}

#[derive(Debug, Clone, PartialEq)]
enum RuntimeMapStorage {
    Small(Vec<MapEntry>),
    Large(IndexMap<MapKey, MapEntry>),
}

impl RuntimeMap {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        if capacity > SMALL_MAP_MAX_ENTRIES {
            return Self {
                storage: RuntimeMapStorage::Large(IndexMap::with_capacity(capacity)),
            };
        }

        Self {
            storage: RuntimeMapStorage::Small(Vec::with_capacity(capacity)),
        }
    }

    pub(crate) fn from_pairs(pairs: Vec<(Data, Data)>) -> ContextResult<Self> {
        let mut map = Self::with_capacity(pairs.len());
        for (key, value) in pairs {
            map.insert(key, value)?;
        }
        Ok(map)
    }

    pub(crate) fn len(&self) -> usize {
        match &self.storage {
            RuntimeMapStorage::Small(entries) => entries.len(),
            RuntimeMapStorage::Large(entries) => entries.len(),
        }
    }

    pub(crate) fn insert(&mut self, key: Data, value: Data) -> ContextResult<()> {
        let key_hash = MapKey::try_from_data(&key)?;

        match &mut self.storage {
            RuntimeMapStorage::Small(entries) => {
                if let Some(entry) = entries.iter_mut().find(|entry| entry.key_hash == key_hash) {
                    entry.value = value;
                    return Ok(());
                }

                if entries.len() >= SMALL_MAP_MAX_ENTRIES {
                    self.promote_to_large();
                    return self.insert_large(key_hash, key, value);
                }

                entries.push(MapEntry {
                    key_hash,
                    key,
                    value,
                });
            }
            RuntimeMapStorage::Large(_) => self.insert_large(key_hash, key, value)?,
        }
        Ok(())
    }

    pub(crate) fn get(&self, key: &Data) -> ContextResult<Option<&Data>> {
        let key_hash = MapKey::try_from_data(key)?;
        Ok(match &self.storage {
            RuntimeMapStorage::Small(entries) => entries
                .iter()
                .find(|entry| entry.key_hash == key_hash)
                .map(|entry| &entry.value),
            RuntimeMapStorage::Large(entries) => entries.get(&key_hash).map(|entry| &entry.value),
        })
    }

    pub(crate) fn get_key(&self, key: &MapKey) -> Option<&Data> {
        match &self.storage {
            RuntimeMapStorage::Small(entries) => entries
                .iter()
                .find(|entry| &entry.key_hash == key)
                .map(|entry| &entry.value),
            RuntimeMapStorage::Large(entries) => entries.get(key).map(|entry| &entry.value),
        }
    }

    pub(crate) fn get_key_mut(&mut self, key: &MapKey) -> Option<&mut Data> {
        match &mut self.storage {
            RuntimeMapStorage::Small(entries) => entries
                .iter_mut()
                .find(|entry| &entry.key_hash == key)
                .map(|entry| &mut entry.value),
            RuntimeMapStorage::Large(entries) => entries.get_mut(key).map(|entry| &mut entry.value),
        }
    }

    pub(crate) fn contains_key(&self, key: &Data) -> ContextResult<bool> {
        let key_hash = MapKey::try_from_data(key)?;
        Ok(match &self.storage {
            RuntimeMapStorage::Small(entries) => {
                entries.iter().any(|entry| entry.key_hash == key_hash)
            }
            RuntimeMapStorage::Large(entries) => entries.contains_key(&key_hash),
        })
    }

    pub(crate) fn remove(&mut self, key: &Data) -> ContextResult<Option<Data>> {
        let key_hash = MapKey::try_from_data(key)?;
        Ok(match &mut self.storage {
            RuntimeMapStorage::Small(entries) => entries
                .iter()
                .position(|entry| entry.key_hash == key_hash)
                .map(|idx| entries.remove(idx).value),
            RuntimeMapStorage::Large(entries) => {
                entries.shift_remove(&key_hash).map(|entry| entry.value)
            }
        })
    }

    pub(crate) fn keys(&self) -> Vec<Data> {
        match &self.storage {
            RuntimeMapStorage::Small(entries) => {
                entries.iter().map(|entry| entry.key.clone()).collect()
            }
            RuntimeMapStorage::Large(entries) => {
                entries.values().map(|entry| entry.key.clone()).collect()
            }
        }
    }

    pub(crate) fn values(&self) -> Vec<Data> {
        match &self.storage {
            RuntimeMapStorage::Small(entries) => {
                entries.iter().map(|entry| entry.value.clone()).collect()
            }
            RuntimeMapStorage::Large(entries) => {
                entries.values().map(|entry| entry.value.clone()).collect()
            }
        }
    }

    pub(crate) fn entries(&self) -> Vec<&MapEntry> {
        match &self.storage {
            RuntimeMapStorage::Small(entries) => entries.iter().collect(),
            RuntimeMapStorage::Large(entries) => entries.values().collect(),
        }
    }

    fn insert_large(&mut self, key_hash: MapKey, key: Data, value: Data) -> ContextResult<()> {
        let RuntimeMapStorage::Large(entries) = &mut self.storage else {
            unreachable!("insert_large requires large storage");
        };

        if let Some(entry) = entries.get_mut(&key_hash) {
            entry.value = value;
        } else {
            entries.insert(
                key_hash.clone(),
                MapEntry {
                    key_hash,
                    key,
                    value,
                },
            );
        }
        Ok(())
    }

    fn promote_to_large(&mut self) {
        let RuntimeMapStorage::Small(entries) =
            std::mem::replace(&mut self.storage, RuntimeMapStorage::Small(Vec::new()))
        else {
            return;
        };

        let mut indexed = IndexMap::with_capacity(entries.len() + 1);
        for entry in entries {
            indexed.insert(entry.key_hash.clone(), entry);
        }
        self.storage = RuntimeMapStorage::Large(indexed);
    }
}

impl MapEntry {
    pub(crate) fn key(&self) -> &Data {
        &self.key
    }

    pub(crate) fn value(&self) -> &Data {
        &self.value
    }
}

impl Eq for RuntimeMap {}

impl Hash for MapKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            MapKey::Int(value) => {
                0u8.hash(state);
                value.hash(state);
            }
            MapKey::String(value) => {
                1u8.hash(state);
                value.hash(state);
            }
            MapKey::Null => {
                2u8.hash(state);
            }
            MapKey::Some(value) => {
                3u8.hash(state);
                value.hash(state);
            }
            MapKey::Tuple(values) => {
                4u8.hash(state);
                values.hash(state);
            }
            MapKey::Exception(value) => {
                5u8.hash(state);
                value.hash(state);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum Data {
    Int(i64),
    Float(f64),
    String(SharedStr),
    /// Reference to a heap-allocated struct (index into Context.heap).
    StructRef(u32),
    /// Reference to a heap-allocated box (slab handle into Context.box_heap).
    /// `generation` is the slot generation at allocation time; it is validated on
    /// every dereference so that handles to freed (and possibly reused)
    /// slots fail fast instead of silently aliasing.
    BoxRef {
        idx: u32,
        generation: u32,
    },
    ManagedReference {
        location: super::ManagedLocation,
        /// Concrete type and origin module for a packaged protocol receiver.
        dispatch: Option<(u32, u32)>,
    },
    /// Proto box reference: stores box slab handle and concrete struct
    /// type_id for dynamic dispatch.
    ///
    /// `origin_module_idx` records the module that produced this reference
    /// (i.e. the module whose `types[concrete_type_id]` is the concrete
    /// struct). Lookups that consult `Context::modules` to resolve method
    /// dispatch must use this module index; the executing frame's module
    /// may not own the receiver's type.
    ///
    /// `generation` is the slot generation at allocation time; see [`Data::BoxRef`].
    ProtoBoxRef {
        box_idx: u32,
        generation: u32,
        concrete_type_id: u32,
        origin_module_idx: u32,
    },
    /// Proto ref reference: stores struct heap index and concrete struct
    /// type_id for dynamic dispatch. `generation` is reserved (currently always 0)
    /// because the struct heap does not yet have a GC; included for symmetry
    /// and to make stale-handle detection a uniform concern.
    /// See [`Data::ProtoBoxRef`] for the meaning of `origin_module_idx`.
    ProtoRefRef {
        ref_idx: u32,
        generation: u32,
        concrete_type_id: u32,
        origin_module_idx: u32,
    },
    /// Exception value (enum variant ID) - used for try-catch as special return value
    Exception(i64),
    /// Array value - immutable collection of Data values
    Array(SharedArray),
    /// Null value for nullable types
    Null,
    /// Some(value) for nullable types
    Some(SharedData),
    /// Closure value: function address + defining module + captured values.
    /// `module_idx` records the module whose bytecode the closure body lives
    /// in, so the closure can be invoked from any other module's frame
    /// (`func_addr` is resolved against, and the closure runs in, this module).
    Closure {
        func_addr: u32,
        module_idx: u32,
        captures: SharedCaptures,
    },
    /// Tuple value - immutable fixed-size collection of heterogeneous Data values
    Tuple(SharedTuple),
    /// Map value - ordered collection of key-value pairs
    Map(SharedMap),
    /// A handle to a host-owned object backing an `@foreign` proto value.
    /// `type_tag` identifies the proto (matches `@foreign(type_tag="...")`),
    /// `handle` is an opaque host-defined token, `owned` distinguishes owning
    /// `box<F>` from non-owning values, and `handle_generation` identifies a
    /// persistent invalidatable `handle<F>`.
    Foreign {
        type_tag: String,
        handle: i64,
        owned: bool,
        handle_generation: Option<u64>,
    },
}

impl PartialEq for Data {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) | (Self::Exception(a), Self::Exception(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::String(a), Self::String(b)) => a == b,
            (Self::StructRef(a), Self::StructRef(b)) => a == b,
            (
                Self::BoxRef {
                    idx: a,
                    generation: ag,
                },
                Self::BoxRef {
                    idx: b,
                    generation: bg,
                },
            ) => a == b && ag == bg,
            (
                Self::ManagedReference { location: a, .. },
                Self::ManagedReference { location: b, .. },
            ) => a == b,
            (
                Self::ProtoBoxRef {
                    box_idx: a,
                    generation: ag,
                    concrete_type_id: at,
                    origin_module_idx: am,
                },
                Self::ProtoBoxRef {
                    box_idx: b,
                    generation: bg,
                    concrete_type_id: bt,
                    origin_module_idx: bm,
                },
            ) => a == b && ag == bg && at == bt && am == bm,
            (
                Self::ProtoRefRef {
                    ref_idx: a,
                    generation: ag,
                    concrete_type_id: at,
                    origin_module_idx: am,
                },
                Self::ProtoRefRef {
                    ref_idx: b,
                    generation: bg,
                    concrete_type_id: bt,
                    origin_module_idx: bm,
                },
            ) => a == b && ag == bg && at == bt && am == bm,
            (Self::Null, Self::Null) => true,
            (Self::Some(a), Self::Some(b)) => a == b,
            (Self::Array(a), Self::Array(b)) | (Self::Tuple(a), Self::Tuple(b)) => a == b,
            (Self::Map(a), Self::Map(b)) => a == b,
            (
                Self::Closure {
                    func_addr: a,
                    module_idx: am,
                    captures: ac,
                },
                Self::Closure {
                    func_addr: b,
                    module_idx: bm,
                    captures: bc,
                },
            ) => a == b && am == bm && ac == bc,
            (
                Self::Foreign {
                    type_tag: a,
                    handle: ah,
                    owned: ao,
                    handle_generation: ag,
                },
                Self::Foreign {
                    type_tag: b,
                    handle: bh,
                    owned: bo,
                    handle_generation: bg,
                },
            ) => a == b && ah == bh && ao == bo && ag == bg,
            _ => false,
        }
    }
}

impl Data {
    pub fn string(value: impl AsRef<str>) -> Self {
        Data::String(Rc::<str>::from(value.as_ref()))
    }

    pub fn array(elements: Vec<Data>) -> Self {
        Data::Array(Rc::new(elements))
    }

    pub fn tuple(elements: Vec<Data>) -> Self {
        Data::Tuple(Rc::new(elements))
    }

    pub fn map(pairs: Vec<(Data, Data)>) -> Self {
        Data::Map(Rc::new(
            RuntimeMap::from_pairs(pairs).expect("Data::map requires hashable keys"),
        ))
    }

    pub(crate) fn try_map(pairs: Vec<(Data, Data)>) -> ContextResult<Self> {
        Ok(Data::Map(Rc::new(RuntimeMap::from_pairs(pairs)?)))
    }

    pub fn some(value: Data) -> Self {
        Data::Some(Rc::new(value))
    }

    pub fn closure(func_addr: u32, module_idx: u32, captures: Vec<Data>) -> Self {
        Data::Closure {
            func_addr,
            module_idx,
            captures: Rc::new(captures),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Data::String(value) => Some(value.as_ref()),
            _ => None,
        }
    }

    pub fn array_elements(&self) -> Option<&[Data]> {
        match self {
            Data::Array(elements) => Some(elements.as_slice()),
            _ => None,
        }
    }

    pub fn tuple_elements(&self) -> Option<&[Data]> {
        match self {
            Data::Tuple(elements) => Some(elements.as_slice()),
            _ => None,
        }
    }

    pub fn map_entries(&self) -> Option<Vec<&MapEntry>> {
        match self {
            Data::Map(map) => Some(map.entries()),
            _ => None,
        }
    }

    pub fn as_some(&self) -> Option<&Data> {
        match self {
            Data::Some(value) => Some(value.as_ref()),
            _ => None,
        }
    }

    pub fn array_elements_mut_in_box(&mut self) -> Option<&mut Vec<Data>> {
        match self {
            Data::Array(elements) => Some(Rc::make_mut(elements)),
            _ => None,
        }
    }

    pub fn map_mut_in_box(&mut self) -> Option<&mut RuntimeMap> {
        match self {
            Data::Map(map) => Some(Rc::make_mut(map)),
            _ => None,
        }
    }
}

impl From<i64> for Data {
    fn from(value: i64) -> Self {
        Data::Int(value)
    }
}

impl From<f64> for Data {
    fn from(value: f64) -> Self {
        Data::Float(value)
    }
}

impl From<String> for Data {
    fn from(value: String) -> Self {
        Data::string(value)
    }
}

impl From<&str> for Data {
    fn from(value: &str) -> Self {
        Data::string(value)
    }
}

macro_rules! arithmetic_op {
    ($self: ident, $op:tt) => {
        let frame = $self.stack_frame_mut()?;
        let (a, b) = frame.pop2()?;
        match (a, b) {
            (Data::Int(a), Data::Int(b)) => {
                frame.push(Data::Int(a $op b));
            }
            (Data::Float(a), Data::Float(b)) => {
                frame.push(Data::Float(a $op b));
            }
            (Data::Int(a), Data::Float(b)) => {
                frame.push(Data::Float((a as f64) $op b));
            }
            (Data::Float(a), Data::Int(b)) => {
                frame.push(Data::Float(a $op (b as f64)));
            }
            (Data::String(_), _) | (_, Data::String(_)) => {
                // Arithmetic on strings is invalid.
                return Err(RuntimeError::Other("Arithmetic on string".to_string()));
            }
            (Data::StructRef(r), _) | (_, Data::StructRef(r)) => {
                return Err(RuntimeError::UnexpectedStructRef(format!(
                    "cannot perform arithmetic on struct reference (ref {})",
                    r
                )));
            }
            (Data::BoxRef { .. }, _) | (_, Data::BoxRef { .. })
            | (Data::ManagedReference { .. }, _) | (_, Data::ManagedReference { .. })
            | (Data::ProtoBoxRef { .. }, _) | (_, Data::ProtoBoxRef { .. })
            | (Data::ProtoRefRef { .. }, _) | (_, Data::ProtoRefRef { .. }) => {
                // Arithmetic on box/proto references is invalid.
                return Err(RuntimeError::Other("Arithmetic on box/proto reference".to_string()));
            }
            (Data::Exception(_), _) | (_, Data::Exception(_)) => {
                // Arithmetic on exceptions is invalid.
                return Err(RuntimeError::Other("Arithmetic on exception value".to_string()));
            }
            (Data::Array(_), _) | (_, Data::Array(_)) => {
                // Arithmetic on arrays is invalid.
                return Err(RuntimeError::Other("Arithmetic on array".to_string()));
            }
            (Data::Null, _) | (_, Data::Null) | (Data::Some(_), _) | (_, Data::Some(_)) => {
                // Arithmetic on nullable values is invalid.
                return Err(RuntimeError::Other("Arithmetic on nullable value".to_string()));
            }
            (Data::Closure { .. }, _) | (_, Data::Closure { .. }) => {
                return Err(RuntimeError::Other("Arithmetic on closure".to_string()));
            }
            (Data::Tuple(_), _) | (_, Data::Tuple(_)) => {
                return Err(RuntimeError::Other("Arithmetic on tuple".to_string()));
            }
            (Data::Map(_), _) | (_, Data::Map(_)) => {
                return Err(RuntimeError::Other("Arithmetic on map".to_string()));
            }
            (Data::Foreign { .. }, _) | (_, Data::Foreign { .. }) => {
                return Err(RuntimeError::Other("Arithmetic on foreign value".to_string()));
            }
        }
    };
}

macro_rules! comparison_op {
    ($self: ident, $op:tt) => {
        let frame = $self.stack_frame_mut()?;
        let (a, b) = frame.pop2()?;
        let is_equality_op = matches!(stringify!($op), "==" | "!=");
        match (a, b) {
            (Data::ManagedReference { location: a, .. }, Data::ManagedReference { location: b, .. })
                if is_equality_op =>
            {
                frame.push(Data::Int(((a == b) $op true) as i64));
            }
            (Data::Int(a), Data::Int(b)) => {
                frame.push(Data::Int((a $op b) as i64));
            }
            (Data::Float(a), Data::Float(b)) => {
                frame.push(Data::Int((a $op b) as i64));
            }
            (Data::Int(a), Data::Float(b)) => {
                frame.push(Data::Int(((a as f64) $op b) as i64));
            }
            (Data::Float(a), Data::Int(b)) => {
                frame.push(Data::Int((a $op (b as f64)) as i64));
            }
            (Data::String(a), Data::String(b)) if is_equality_op => {
                frame.push(Data::Int((a $op b) as i64));
            }
            // Null equality comparisons
            (Data::Null, Data::Null) if is_equality_op => {
                frame.push(Data::Int(("null" $op "null") as i64));
            }
            (Data::Null, Data::Some(_)) | (Data::Some(_), Data::Null) if is_equality_op => {
                frame.push(Data::Int(("null" $op "some") as i64));
            }
            (Data::Some(_), Data::Some(_)) if is_equality_op => {
                // Two Some values: consider them equal for null-checking purposes
                // (the type system ensures this is only used for == null / != null)
                frame.push(Data::Int(("some" $op "some") as i64));
            }
            (Data::String(_), _) | (_, Data::String(_)) => {
                return Err(RuntimeError::Other("Comparison on string".to_string()));
            }
            (Data::StructRef(r), _) | (_, Data::StructRef(r)) => {
                return Err(RuntimeError::UnexpectedStructRef(format!(
                    "cannot compare struct reference (ref {}) with non-struct value",
                    r
                )));
            }
            (Data::BoxRef { .. }, _) | (_, Data::BoxRef { .. })
            | (Data::ManagedReference { .. }, _) | (_, Data::ManagedReference { .. })
            | (Data::ProtoBoxRef { .. }, _) | (_, Data::ProtoBoxRef { .. })
            | (Data::ProtoRefRef { .. }, _) | (_, Data::ProtoRefRef { .. }) => {
                return Err(RuntimeError::Other("Comparison on box/proto reference".to_string()));
            }
            (Data::Exception(_), _) | (_, Data::Exception(_)) => {
                return Err(RuntimeError::Other("Comparison on exception value".to_string()));
            }
            (Data::Array(_), _) | (_, Data::Array(_)) => {
                return Err(RuntimeError::Other("Comparison on array".to_string()));
            }
            (Data::Null, _) | (_, Data::Null) | (Data::Some(_), _) | (_, Data::Some(_)) => {
                return Err(RuntimeError::Other("Comparison on nullable value".to_string()));
            }
            (Data::Closure { .. }, _) | (_, Data::Closure { .. }) => {
                return Err(RuntimeError::Other("Comparison on closure".to_string()));
            }
            (Data::Tuple(_), _) | (_, Data::Tuple(_)) => {
                return Err(RuntimeError::Other("Comparison on tuple".to_string()));
            }
            (Data::Map(_), _) | (_, Data::Map(_)) => {
                return Err(RuntimeError::Other("Comparison on map".to_string()));
            }
            (Data::Foreign { .. }, _) | (_, Data::Foreign { .. }) => {
                return Err(RuntimeError::Other("Comparison on foreign value".to_string()));
            }
        }
    };
}

impl super::Context {
    pub(crate) fn values_equal(&self, left: &Data, right: &Data) -> ContextResult<bool> {
        let mut pending = vec![(left, right)];
        let mut structs = std::collections::HashSet::new();
        let mut views = std::collections::HashSet::new();
        while let Some((left, right)) = pending.pop() {
            match (left, right) {
                (Data::Int(integer), Data::Float(float))
                | (Data::Float(float), Data::Int(integer))
                    if *integer as f64 == *float => {}
                (Data::StructRef(left), Data::StructRef(right)) => {
                    if !structs.insert((*left, *right)) {
                        continue;
                    }
                    let left = self.heap.get(*left as usize).ok_or_else(|| {
                        RuntimeError::Other(
                            "Invalid struct reference during value comparison".into(),
                        )
                    })?;
                    let right = self.heap.get(*right as usize).ok_or_else(|| {
                        RuntimeError::Other(
                            "Invalid struct reference during value comparison".into(),
                        )
                    })?;
                    if left.fields.len() != right.fields.len() {
                        return Ok(false);
                    }
                    pending.extend(left.fields.iter().zip(&right.fields));
                }
                (Data::Array(left), Data::Array(right))
                | (Data::Tuple(left), Data::Tuple(right)) => {
                    if left.len() != right.len() {
                        return Ok(false);
                    }
                    pending.extend(left.iter().zip(right.iter()));
                }
                (Data::Map(left), Data::Map(right)) => {
                    if left.len() != right.len() {
                        return Ok(false);
                    }
                    for entry in left.entries() {
                        let Some(value) = right.get(&entry.key)? else {
                            return Ok(false);
                        };
                        pending.push((&entry.value, value));
                    }
                }
                (Data::Some(left), Data::Some(right)) => pending.push((left, right)),
                (
                    Data::ManagedReference { location: left, .. },
                    Data::ManagedReference {
                        location: right, ..
                    },
                ) => {
                    self.read_location(left)?;
                    self.read_location(right)?;
                    if !left.retainable && !right.retainable {
                        if views.insert((left.clone(), right.clone())) {
                            pending.push((self.read_location(left)?, self.read_location(right)?));
                        }
                    } else if left != right {
                        return Ok(false);
                    }
                }
                (
                    Data::ManagedReference { location, .. },
                    Data::BoxRef { .. } | Data::ProtoBoxRef { .. },
                )
                | (
                    Data::BoxRef { .. } | Data::ProtoBoxRef { .. },
                    Data::ManagedReference { location, .. },
                ) => {
                    let other = if matches!(left, Data::ManagedReference { .. }) {
                        right
                    } else {
                        left
                    };
                    if *location != self.location_from_data(other.clone())? {
                        return Ok(false);
                    }
                }
                _ if left == right => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    pub(crate) fn copy_value(&mut self, value: Data) -> ContextResult<Data> {
        self.copy_value_graph(value, &mut std::collections::HashMap::new())
    }

    fn copy_value_graph(
        &mut self,
        value: Data,
        structs: &mut std::collections::HashMap<u32, u32>,
    ) -> ContextResult<Data> {
        match value {
            Data::StructRef(index) => {
                if let Some(copy) = structs.get(&index) {
                    return Ok(Data::StructRef(*copy));
                }
                let fields = self
                    .heap
                    .get(index as usize)
                    .ok_or_else(|| {
                        RuntimeError::Other("Invalid struct reference during value copy".into())
                    })?
                    .fields
                    .clone();
                let copy = self.heap.len() as u32;
                self.heap.push(Struct { fields: Vec::new() });
                structs.insert(index, copy);
                let fields = fields
                    .into_iter()
                    .map(|field| self.copy_value_graph(field, structs))
                    .collect::<ContextResult<Vec<_>>>()?;
                self.heap[copy as usize].fields = fields;
                Ok(Data::StructRef(copy))
            }
            Data::Array(ref elements) | Data::Tuple(ref elements) => {
                let is_tuple = matches!(value, Data::Tuple(_));
                let elements = elements
                    .iter()
                    .cloned()
                    .map(|element| self.copy_value_graph(element, structs))
                    .collect::<ContextResult<Vec<_>>>()?;
                Ok(if is_tuple {
                    Data::tuple(elements)
                } else {
                    Data::array(elements)
                })
            }
            Data::Map(map) => {
                let pairs = map
                    .entries()
                    .into_iter()
                    .map(|entry| {
                        Ok((
                            entry.key.clone(),
                            self.copy_value_graph(entry.value.clone(), structs)?,
                        ))
                    })
                    .collect::<ContextResult<Vec<_>>>()?;
                Ok(Data::Map(Rc::new(RuntimeMap::from_pairs(pairs)?)))
            }
            Data::Some(inner) => Ok(Data::Some(Rc::new(
                self.copy_value_graph(inner.as_ref().clone(), structs)?,
            ))),
            other => Ok(other),
        }
    }
}

pub struct StackFrame {
    pub params: Vec<Data>,
    pub locals: Vec<Data>,
    pub stack: Vec<Data>,
    pub pc: usize,
    pub module_idx: usize, // Which module this frame is executing from
    pub(crate) local_locations: Vec<Option<super::ManagedLocation>>,
    pub(crate) parameter_locations: Vec<Option<super::ManagedLocation>>,
}

impl StackFrame {
    pub(crate) fn new() -> Self {
        Self {
            params: Vec::new(),
            locals: Vec::new(),
            stack: Vec::new(),
            pc: std::usize::MAX,
            module_idx: 0, // Default to main module
            local_locations: Vec::new(),
            parameter_locations: Vec::new(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.params.clear();
        self.locals.clear();
        self.stack.clear();
        self.pc = std::usize::MAX;
        self.module_idx = 0;
        self.local_locations.clear();
        self.parameter_locations.clear();
    }

    pub(crate) fn pop(&mut self) -> ContextResult<Data> {
        self.stack.pop().ok_or(RuntimeError::StackUnderflow)
    }

    pub(crate) fn pop2(&mut self) -> ContextResult<(Data, Data)> {
        let b = self.pop()?;
        let a = self.pop()?;
        Ok((a, b))
    }

    pub(crate) fn push(&mut self, value: Data) {
        self.stack.push(value);
    }
}

pub struct Struct {
    pub fields: Vec<Data>,
}
