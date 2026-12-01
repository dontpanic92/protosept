use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use bincode::Options;
use sha2::{Digest, Sha256};

use crate::bytecode::Module;

const MAGIC: &[u8; 8] = b"P7BCODE1";
const HEADER_LEN: usize = MAGIC.len() + 4 + 8 + 32;
pub const FORMAT_VERSION: u32 = 3;
pub const MAX_ARTIFACT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactHeader {
    pub format_version: u32,
    pub payload_len: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModuleDependency {
    pub module_path_id: u32,
    pub module_id: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FlatModule {
    pub module_path_id: u32,
    pub module: Module,
    pub dependencies: Vec<ModuleDependency>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FlatArtifact {
    pub root_module_id: u32,
    pub strings: Vec<String>,
    pub modules: Vec<FlatModule>,
}

impl FlatArtifact {
    pub fn module_path(&self, module_id: usize) -> Result<&str, ArtifactError> {
        let entry = self
            .modules
            .get(module_id)
            .ok_or_else(|| ArtifactError::Validate("module id is out of bounds".to_string()))?;
        self.strings
            .get(entry.module_path_id as usize)
            .map(String::as_str)
            .ok_or_else(|| ArtifactError::Validate("module string id is out of bounds".to_string()))
    }

    pub fn restore_module(&self, module_id: usize) -> Result<Module, ArtifactError> {
        let entry = self
            .modules
            .get(module_id)
            .ok_or_else(|| ArtifactError::Validate("module id is out of bounds".to_string()))?;
        let mut module = entry.module.clone();
        restore_module_strings(&mut module, &self.strings)?;
        Ok(module)
    }

    pub fn to_module(self) -> Result<Module, ArtifactError> {
        self.validate()?;
        fn materialize(
            flat: &FlatArtifact,
            module_id: u32,
            active: &mut BTreeSet<u32>,
            memo: &mut BTreeMap<u32, Module>,
        ) -> Result<Module, ArtifactError> {
            if let Some(module) = memo.get(&module_id) {
                return Ok(module.clone());
            }
            if !active.insert(module_id) {
                return Err(ArtifactError::Validate(
                    "cyclic module dependency graph".to_string(),
                ));
            }
            let entry = &flat.modules[module_id as usize];
            let mut module = entry.module.clone();
            restore_module_strings(&mut module, &flat.strings)?;
            for dependency in &entry.dependencies {
                module.imported_modules.insert(
                    flat.strings
                        .get(dependency.module_path_id as usize)
                        .ok_or_else(|| ArtifactError::Validate("invalid string id".to_string()))?
                        .clone(),
                    Box::new(materialize(flat, dependency.module_id, active, memo)?),
                );
            }
            active.remove(&module_id);
            memo.insert(module_id, module.clone());
            Ok(module)
        }

        materialize(
            &self,
            self.root_module_id,
            &mut BTreeSet::new(),
            &mut BTreeMap::new(),
        )
    }

    pub fn validate(&self) -> Result<(), ArtifactError> {
        if self.modules.is_empty() {
            return Err(ArtifactError::Validate(
                "artifact contains no modules".to_string(),
            ));
        }
        if self.root_module_id as usize >= self.modules.len() {
            return Err(ArtifactError::Validate(
                "root module id is out of bounds".to_string(),
            ));
        }
        let module_count = self.modules.len();
        let module_paths = self
            .modules
            .iter()
            .map(|entry| {
                self.strings
                    .get(entry.module_path_id as usize)
                    .map(String::as_str)
            })
            .collect::<Vec<_>>();
        let mut paths = BTreeSet::new();
        let mut unique_strings = BTreeSet::new();
        for string in &self.strings {
            if !unique_strings.insert(string.as_str()) {
                return Err(ArtifactError::Validate(format!(
                    "global string table contains duplicate {:?}",
                    string
                )));
            }
        }
        for (module_id, entry) in self.modules.iter().enumerate() {
            let Some(module_path) = self.strings.get(entry.module_path_id as usize) else {
                return Err(ArtifactError::Validate(
                    "module path string id is out of bounds".to_string(),
                ));
            };
            if module_path.is_empty() || !paths.insert(module_path.as_str()) {
                return Err(ArtifactError::Validate(format!(
                    "duplicate or empty module path {:?}",
                    module_path
                )));
            }
            if !entry.module.imported_modules.is_empty() {
                return Err(ArtifactError::Validate(format!(
                    "module {:?} contains a nested import graph",
                    module_path
                )));
            }
            let mut restored = self.restore_module(module_id)?;
            restored
                .validate_for_execution()
                .map_err(ArtifactError::Validate)?;
            let mut dependencies = BTreeSet::new();
            for dependency in &entry.dependencies {
                if dependency.module_id as usize >= module_count {
                    return Err(ArtifactError::Validate(format!(
                        "dependency {:?} in {:?} is out of bounds",
                        self.strings
                            .get(dependency.module_path_id as usize)
                            .map(String::as_str)
                            .unwrap_or("<invalid string id>"),
                        module_path
                    )));
                }
                let dependency_path = self
                    .strings
                    .get(dependency.module_path_id as usize)
                    .ok_or_else(|| {
                        ArtifactError::Validate(
                            "dependency module path string id is out of bounds".to_string(),
                        )
                    })?;
                if module_paths[dependency.module_id as usize] != Some(dependency_path.as_str()) {
                    return Err(ArtifactError::Validate(format!(
                        "dependency {:?} in {:?} targets module {:?}",
                        dependency_path,
                        module_path,
                        module_paths[dependency.module_id as usize]
                            .unwrap_or("<invalid string id>")
                    )));
                }
                if !dependencies.insert(dependency_path.as_str()) {
                    return Err(ArtifactError::Validate(format!(
                        "duplicate dependency {:?} in {:?}",
                        dependency_path, module_path
                    )));
                }
            }
        }
        let mut active = BTreeSet::new();
        let mut visited = BTreeSet::new();
        fn visit(
            artifact: &FlatArtifact,
            module_id: u32,
            active: &mut BTreeSet<u32>,
            visited: &mut BTreeSet<u32>,
        ) -> Result<(), ArtifactError> {
            if visited.contains(&module_id) {
                return Ok(());
            }
            if !active.insert(module_id) {
                return Err(ArtifactError::Validate(
                    "cyclic module dependency graph".to_string(),
                ));
            }
            for dependency in &artifact.modules[module_id as usize].dependencies {
                visit(artifact, dependency.module_id, active, visited)?;
            }
            active.remove(&module_id);
            visited.insert(module_id);
            Ok(())
        }
        visit(self, self.root_module_id, &mut active, &mut visited)?;
        if visited.len() != self.modules.len() {
            return Err(ArtifactError::Validate(
                "artifact contains modules unreachable from its root".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactError {
    TooLarge { actual: usize, maximum: usize },
    InvalidMagic,
    Truncated,
    TrailingData { expected: usize, actual: usize },
    UnsupportedVersion { found: u32, supported: u32 },
    ChecksumMismatch,
    Encode(String),
    Decode(String),
    Validate(String),
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { actual, maximum } => write!(
                f,
                "bytecode artifact is too large ({actual} bytes, maximum {maximum})"
            ),
            Self::InvalidMagic => write!(f, "invalid protosept bytecode artifact magic"),
            Self::Truncated => write!(f, "truncated protosept bytecode artifact"),
            Self::TrailingData { expected, actual } => write!(
                f,
                "bytecode artifact length mismatch (expected {expected} bytes, found {actual})"
            ),
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported protosept bytecode format version {found} (supported {supported})"
            ),
            Self::ChecksumMismatch => write!(f, "protosept bytecode artifact checksum mismatch"),
            Self::Encode(message) => write!(f, "cannot encode bytecode artifact: {message}"),
            Self::Decode(message) => write!(f, "cannot decode bytecode artifact: {message}"),
            Self::Validate(message) => write!(f, "invalid protosept bytecode artifact: {message}"),
        }
    }
}

impl std::error::Error for ArtifactError {}

pub fn encode(module: &Module) -> Result<Vec<u8>, ArtifactError> {
    let root_path = module
        .symbols
        .first()
        .map(|symbol| symbol.name.to_string())
        .ok_or_else(|| ArtifactError::Validate("root module has no symbol".to_string()))?;
    let mut builder = FlatBuilder::default();
    let root_module_id = builder.add(&root_path, module)?;
    let artifact = FlatArtifact {
        root_module_id,
        strings: builder.strings,
        modules: builder.modules,
    };
    encode_flat(&artifact)
}

fn encode_flat(artifact: &FlatArtifact) -> Result<Vec<u8>, ArtifactError> {
    let options = bincode::DefaultOptions::new().with_fixint_encoding();
    let payload = options
        .serialize(artifact)
        .map_err(|error| ArtifactError::Encode(error.to_string()))?;
    encode_payload(payload)
}

fn encode_payload(payload: Vec<u8>) -> Result<Vec<u8>, ArtifactError> {
    let total_len = HEADER_LEN
        .checked_add(payload.len())
        .ok_or(ArtifactError::TooLarge {
            actual: usize::MAX,
            maximum: MAX_ARTIFACT_BYTES,
        })?;
    if total_len > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge {
            actual: total_len,
            maximum: MAX_ARTIFACT_BYTES,
        });
    }
    let checksum = Sha256::digest(&payload);
    let mut bytes = Vec::with_capacity(total_len);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&checksum);
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

pub fn decode_flat(bytes: &[u8]) -> Result<FlatArtifact, ArtifactError> {
    let (header, payload) = inspect(bytes)?;
    if header.format_version != FORMAT_VERSION {
        return Err(ArtifactError::UnsupportedVersion {
            found: header.format_version,
            supported: FORMAT_VERSION,
        });
    }
    let expected_checksum = &bytes[MAGIC.len() + 4 + 8..HEADER_LEN];
    if Sha256::digest(payload).as_slice() != expected_checksum {
        return Err(ArtifactError::ChecksumMismatch);
    }
    let options = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_ARTIFACT_BYTES as u64)
        .reject_trailing_bytes();
    let artifact: FlatArtifact = options
        .deserialize(payload)
        .map_err(|error| ArtifactError::Decode(error.to_string()))?;
    artifact.validate()?;
    Ok(artifact)
}

pub fn decode(bytes: &[u8]) -> Result<Module, ArtifactError> {
    decode_flat(bytes)?.to_module()
}

pub fn inspect(bytes: &[u8]) -> Result<(ArtifactHeader, &[u8]), ArtifactError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge {
            actual: bytes.len(),
            maximum: MAX_ARTIFACT_BYTES,
        });
    }
    if bytes.len() < MAGIC.len() {
        return Err(ArtifactError::Truncated);
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(ArtifactError::InvalidMagic);
    }
    if bytes.len() < HEADER_LEN {
        return Err(ArtifactError::Truncated);
    }
    let version_start = MAGIC.len();
    let len_start = version_start + 4;
    let format_version = u32::from_le_bytes(bytes[version_start..len_start].try_into().unwrap());
    let payload_len = u64::from_le_bytes(bytes[len_start..len_start + 8].try_into().unwrap());
    let expected_len = HEADER_LEN
        .checked_add(
            usize::try_from(payload_len).map_err(|_| ArtifactError::TooLarge {
                actual: usize::MAX,
                maximum: MAX_ARTIFACT_BYTES,
            })?,
        )
        .ok_or(ArtifactError::TooLarge {
            actual: usize::MAX,
            maximum: MAX_ARTIFACT_BYTES,
        })?;
    if bytes.len() < expected_len {
        return Err(ArtifactError::Truncated);
    }
    if bytes.len() > expected_len {
        return Err(ArtifactError::TrailingData {
            expected: expected_len,
            actual: bytes.len(),
        });
    }
    Ok((
        ArtifactHeader {
            format_version,
            payload_len,
        },
        &bytes[HEADER_LEN..],
    ))
}

#[derive(Default)]
struct FlatBuilder {
    strings: Vec<String>,
    string_ids: BTreeMap<String, u32>,
    modules: Vec<FlatModule>,
    ids: BTreeMap<String, u32>,
    fingerprints: BTreeMap<String, Vec<u8>>,
    active: BTreeSet<String>,
}

impl FlatBuilder {
    fn add(&mut self, module_path: &str, module: &Module) -> Result<u32, ArtifactError> {
        let mut stripped = module.clone();
        let imports = std::mem::take(&mut stripped.imported_modules);
        let mut intern = |value: &str| Ok(format!("\0{}", self.intern(value)));
        rewrite_module_strings(&mut stripped, &mut intern)?;
        let fingerprint = stripped.to_bytes();
        if let Some(existing) = self.ids.get(module_path) {
            if self.fingerprints.get(module_path) != Some(&fingerprint) {
                return Err(ArtifactError::Validate(format!(
                    "module {:?} has inconsistent compiled variants",
                    module_path
                )));
            }
            return Ok(*existing);
        }
        if !self.active.insert(module_path.to_string()) {
            return Err(ArtifactError::Validate(format!(
                "cyclic module dependency at {module_path:?}"
            )));
        }
        let module_id = self.modules.len() as u32;
        let module_path_id = self.intern(module_path);
        self.ids.insert(module_path.to_string(), module_id);
        self.fingerprints
            .insert(module_path.to_string(), fingerprint);
        self.modules.push(FlatModule {
            module_path_id,
            module: stripped,
            dependencies: Vec::new(),
        });
        let mut dependencies = Vec::new();
        for (path, imported) in imports {
            dependencies.push(ModuleDependency {
                module_path_id: self.intern(&path),
                module_id: self.add(&path, &imported)?,
            });
        }
        self.modules[module_id as usize].dependencies = dependencies;
        self.active.remove(module_path);
        Ok(module_id)
    }

    fn intern(&mut self, value: &str) -> u32 {
        if let Some(id) = self.string_ids.get(value) {
            return *id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(value.to_string());
        self.string_ids.insert(value.to_string(), id);
        id
    }
}

fn rewrite_string(
    value: &mut String,
    rewrite: &mut impl FnMut(&str) -> Result<String, ArtifactError>,
) -> Result<(), ArtifactError> {
    *value = rewrite(value)?;
    Ok(())
}

fn rewrite_interned(
    value: &mut crate::intern::InternedString,
    rewrite: &mut impl FnMut(&str) -> Result<String, ArtifactError>,
) -> Result<(), ArtifactError> {
    *value = crate::intern::InternedString::from(rewrite(value.as_str())?);
    Ok(())
}

fn restore_module_strings(module: &mut Module, strings: &[String]) -> Result<(), ArtifactError> {
    rewrite_module_strings(module, &mut |value| {
        let id = value
            .strip_prefix('\0')
            .and_then(|id| id.parse::<usize>().ok())
            .ok_or_else(|| ArtifactError::Validate("invalid string id marker".to_string()))?;
        strings
            .get(id)
            .cloned()
            .ok_or_else(|| ArtifactError::Validate(format!("string id {id} is out of bounds")))
    })
}

fn rewrite_module_strings(
    module: &mut Module,
    rewrite: &mut impl FnMut(&str) -> Result<String, ArtifactError>,
) -> Result<(), ArtifactError> {
    use crate::semantic::{Constant, SymbolKind, TypeDefinition};

    for value in &mut module.string_constants {
        rewrite_string(value, rewrite)?;
    }
    let old_generic = std::mem::take(&mut module.generic_instantiations);
    for (mut key, mut value) in old_generic {
        rewrite_string(&mut key, rewrite)?;
        rewrite_string(&mut value, rewrite)?;
        module.generic_instantiations.insert(key, value);
    }
    for symbol in &mut module.symbols {
        rewrite_interned(&mut symbol.name, rewrite)?;
        rewrite_interned(&mut symbol.qualified_name, rewrite)?;
        let children = std::mem::take(&mut symbol.children);
        for (mut name, id) in children {
            rewrite_interned(&mut name, rewrite)?;
            symbol.children.insert(name, id);
        }
        match &mut symbol.kind {
            SymbolKind::Constant(Constant::String(value)) => rewrite_interned(value, rewrite)?,
            SymbolKind::HostMethod {
                dispatcher_name,
                method_name,
                type_tag,
                return_ty,
                ..
            } => {
                rewrite_interned(dispatcher_name, rewrite)?;
                rewrite_interned(method_name, rewrite)?;
                rewrite_interned(type_tag, rewrite)?;
                rewrite_host_return(return_ty, rewrite)?;
            }
            _ => {}
        }
    }
    for function in &mut module.functions {
        rewrite_interned(&mut function.qualified_name, rewrite)?;
        for value in &mut function.param_names {
            rewrite_interned(value, rewrite)?;
        }
        for value in function.param_default_thunks.iter_mut().flatten() {
            rewrite_interned(value, rewrite)?;
        }
        if let Some(value) = &mut function.intrinsic_name {
            rewrite_interned(value, rewrite)?;
        }
        for value in &mut function.type_parameters {
            rewrite_interned(value, rewrite)?;
        }
        for bounds in &mut function.type_param_bounds {
            for value in bounds {
                rewrite_interned(value, rewrite)?;
            }
        }
    }
    for definition in &mut module.types {
        match definition {
            TypeDefinition::Enum(definition) => {
                rewrite_interned(&mut definition.qualified_name, rewrite)?;
                for (value, _) in &mut definition.variants {
                    rewrite_interned(value, rewrite)?;
                }
                for value in &mut definition.type_parameters {
                    rewrite_interned(value, rewrite)?;
                }
                for bounds in &mut definition.type_param_bounds {
                    for value in bounds {
                        rewrite_interned(value, rewrite)?;
                    }
                }
                if let Some(value) = &mut definition.source_module {
                    rewrite_interned(value, rewrite)?;
                }
            }
            TypeDefinition::Struct(definition) => {
                rewrite_interned(&mut definition.qualified_name, rewrite)?;
                for (value, _) in &mut definition.fields {
                    rewrite_interned(value, rewrite)?;
                }
                for value in definition.field_default_thunks.iter_mut().flatten() {
                    rewrite_interned(value, rewrite)?;
                }
                for value in &mut definition.type_parameters {
                    rewrite_interned(value, rewrite)?;
                }
                for bounds in &mut definition.type_param_bounds {
                    for value in bounds {
                        rewrite_interned(value, rewrite)?;
                    }
                }
                if let Some(value) = &mut definition.source_module {
                    rewrite_interned(value, rewrite)?;
                }
            }
            TypeDefinition::Proto(definition) => {
                rewrite_interned(&mut definition.qualified_name, rewrite)?;
                for (value, _, _) in &mut definition.methods {
                    rewrite_interned(value, rewrite)?;
                }
                for value in &mut definition.type_parameters {
                    rewrite_interned(value, rewrite)?;
                }
                for bounds in &mut definition.type_param_bounds {
                    for value in bounds {
                        rewrite_interned(value, rewrite)?;
                    }
                }
                if let Some(value) = &mut definition.foreign_type_tag {
                    rewrite_interned(value, rewrite)?;
                }
                if let Some(value) = &mut definition.foreign_uuid {
                    rewrite_interned(value, rewrite)?;
                }
                if let Some(value) = &mut definition.foreign_finalizer {
                    rewrite_interned(value, rewrite)?;
                }
            }
        }
    }
    for variable in &mut module.module_variables {
        rewrite_interned(&mut variable.name, rewrite)?;
    }
    Ok(())
}

fn rewrite_host_return(
    ty: &mut crate::semantic::HostReturnTy,
    rewrite: &mut impl FnMut(&str) -> Result<String, ArtifactError>,
) -> Result<(), ArtifactError> {
    use crate::semantic::HostReturnTy;
    match ty {
        HostReturnTy::Foreign { type_tag } => rewrite_interned(type_tag, rewrite),
        HostReturnTy::Optional(inner) | HostReturnTy::Array(inner) => {
            rewrite_host_return(inner, rewrite)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_flat_module_and_executes() {
        let module = crate::compile("fn answer() -> int { 42 }".to_string()).unwrap();
        let bytes = module.to_artifact_bytes().unwrap();
        let decoded = decode_flat(&bytes).unwrap();
        assert_eq!(decoded.modules.len(), 2);
        let mut runtime = crate::embedding::Runtime::new();
        runtime.load_artifact_bytes(&bytes).unwrap();
        let outcome = runtime.call("answer", Vec::new()).unwrap();
        assert!(matches!(
            outcome,
            crate::embedding::CallOutcome::Returned(Some(crate::interpreter::context::Data::Int(
                42
            )))
        ));
    }

    #[test]
    fn raw_module_api_reconstructs_flat_artifact() {
        let module = crate::compile("fn answer() -> int { 42 }".to_string()).unwrap();
        let decoded = Module::from_artifact_bytes(&module.to_artifact_bytes().unwrap()).unwrap();
        assert!(decoded.imported_modules.contains_key("builtin"));
    }

    #[test]
    fn stores_shared_import_once() {
        let mut provider = crate::InMemoryModuleProvider::new();
        provider.add_module(
            "shared".to_string(),
            "pub fn value() -> int { 7 }".to_string(),
        );
        provider.add_module(
            "left".to_string(),
            "import shared; pub fn value() -> int { shared.value() }".to_string(),
        );
        provider.add_module(
            "right".to_string(),
            "import shared; pub fn value() -> int { shared.value() }".to_string(),
        );
        let module = crate::compile_with_provider(
            "import left; import right; fn answer() -> int { left.value() + right.value() }"
                .to_string(),
            Box::new(provider),
        )
        .unwrap();
        let artifact = decode_flat(&module.to_artifact_bytes().unwrap()).unwrap();
        assert_eq!(
            artifact
                .modules
                .iter()
                .filter(|m| artifact.strings[m.module_path_id as usize] == "shared")
                .count(),
            1
        );
        assert!(artifact.modules.len() < 7);
    }

    #[test]
    fn direct_loading_initializes_dependencies_before_root() {
        let mut provider = crate::InMemoryModuleProvider::new();
        provider.add_module(
            "counter".to_string(),
            "pub let VALUE: int = 40 + 2;".to_string(),
        );
        let module = crate::compile_with_provider(
            "import counter; pub let ANSWER: int = counter.VALUE; fn read_answer() -> int { ANSWER }"
                .to_string(),
            Box::new(provider),
        )
        .unwrap();
        let mut runtime = crate::embedding::Runtime::new();
        runtime
            .load_artifact_bytes(&module.to_artifact_bytes().unwrap())
            .unwrap();
        assert!(matches!(
            runtime.call("read_answer", Vec::new()).unwrap(),
            crate::embedding::CallOutcome::Returned(Some(crate::interpreter::context::Data::Int(
                42
            )))
        ));
    }

    #[test]
    fn rejects_corruption_and_unsupported_versions() {
        let module = crate::compile("fn answer() -> int { 42 }".to_string()).unwrap();
        let mut bytes = module.to_artifact_bytes().unwrap();
        let checksum_offset = MAGIC.len() + 4 + 8;
        bytes[checksum_offset] ^= 1;
        assert_eq!(
            Module::from_artifact_bytes(&bytes).unwrap_err(),
            ArtifactError::ChecksumMismatch
        );
        bytes[checksum_offset] ^= 1;
        bytes[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(
            Module::from_artifact_bytes(&bytes).unwrap_err(),
            ArtifactError::UnsupportedVersion {
                found: 99,
                supported: FORMAT_VERSION
            }
        ));
    }

    #[test]
    fn artifact_bytes_are_deterministic() {
        let source = "pub fn z() -> int { 1 } pub fn a() -> int { 2 }".to_string();
        let first = crate::compile(source.clone()).unwrap();
        let second = crate::compile(source).unwrap();
        assert_eq!(
            first.to_artifact_bytes().unwrap(),
            second.to_artifact_bytes().unwrap()
        );
    }
}
