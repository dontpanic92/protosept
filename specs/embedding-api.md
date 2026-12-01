# Protosept Embedding API

Status: initial implementation

The embedding API provides a stable layer above the interpreter's internal
stack-oriented `Context` API.

## Script calls

`embedding::Runtime` owns one interpreter context and loaded module graph.

```rust
match runtime.call("main", arguments)? {
    CallOutcome::Returned(value) => { /* normal return */ }
    CallOutcome::Threw(error) => { /* uncaught Protosept throw */ }
    CallOutcome::Trapped(trap) => { /* runtime failure */ }
}
```

Function lookup and arity validation happen before execution and return errors
instead of panicking. A trapped call restores the interpreter frame depth, so
the runtime remains usable for subsequent calls.

`Returned(None)` currently represents a unit return because the interpreter
does not have a dedicated runtime `unit` value.

## Precompiled modules

Build tools can serialize a compiled `Module` with
`Module::to_artifact_bytes()`. The resulting `.p7bc` artifact contains a
versioned header, payload length, SHA-256 checksum, a global string table, and a
flat table of unique modules. Module paths, symbol names, qualified names, host
tags, and string constants use global string IDs. Each module entry holds its
dependency aliases and module IDs, so both shared imports and repeated metadata
strings are stored once. Map-bearing serialized structures use stable ordering
so rebuilding the same source produces deterministic bytes.

Hosts load artifacts with `Runtime::load_artifact_bytes` or
`decode_flat`, which reject unsupported format versions, corruption, trailing
bytes, oversized inputs, and invalid bytecode before the module is executed.
`Runtime::load_artifact_bytes` restores the ID-backed metadata while loading the
flat table directly and does not rebuild a recursive module tree.
`Module::from_artifact_bytes` remains a
compatibility helper that reconstructs that tree. `p7 build` emits this
format. `Module::to_bytes` and `Module::from_bytes` remain low-level
raw-serialization compatibility helpers; new embedding integrations should use
the versioned artifact API.

## Typed native functions

Native functions are registered with a monomorphic `NativeSignature`:

```rust
runtime.register_native_function(
    "host.add",
    NativeSignature::new(
        vec![NativeType::Int, NativeType::Int],
        Some(NativeType::Int),
    ),
    |_context, args| {
        // Return Some(value), or None for unit.
        Ok(Some(Data::Int(42)))
    },
);
```

The adapter:

- Captures extension state through an ordinary Rust closure.
- Removes exactly the declared number of arguments from the VM stack.
- Preserves source argument order.
- Validates argument and return runtime shapes.
- Converts mismatches into runtime traps.

Arguments, other evaluation-stack temporaries, and results returned by
`Context::call_closure` remain GC roots for the duration of a host invocation,
including subsequent re-entrant calls. Temporary roots are released on success
or a reported host error. Host code retaining values after returning must still
use an explicit root.

The older `register_host_function` API remains available for builtins and
foreign-proto compatibility, but now accepts stateful closures. New extensions
should use typed native functions.

## Rooted values

`Runtime::try_root(value)` and `Context::root_value(value)` validate runtime
identity and recursively reject scoped views before creating a runtime-scoped
`RootedValue`. The latter is also available inside native callbacks. Clones
share one root, and dropping the final clone schedules removal from the runtime's
GC roots. `Runtime::root` remains the trusted, unchecked creation API for
compatibility; prefer the checked APIs at new host boundaries.

A root:

- Keeps recursively referenced values alive.
- Is rejected when used with a different runtime.
- Can be resolved only while its runtime remains alive.

Root release is flushed before and after `Runtime` script calls, before mutable
runtime context access, before creating another root, and before collection
(including collection initiated directly on a `Context`).

Managed references (`&T`, language spec §7.5) trace location owners and
projections through roots, native arguments, callbacks, and protocol receivers.
`NativeType::ManagedReference` accepts retainable runtime-owned locations.
Typed native arguments/results validate runtime identity and recursively
traverse their backing graph; native results cannot launder scoped views into
retained values, including through `Any` or aggregates. Unowned native pointers
cannot become safe retainable references. Existing foreign-box ownership and
finalization are unchanged. The legacy raw stack/heap API remains a trusted,
unchecked interface; prefer typed native registrations.

GC follows only reachable struct graphs, including borrowed protocol receivers;
historical struct allocations are not roots. Struct storage itself is currently
not reclaimed or compacted. This does not keep otherwise unreachable managed
cells alive, and traversal is cycle-safe across struct and box edges.

The internal location foundation uses stable generational managed-cell handles
and owner-relative fixed-field projections. Its bytecode opcodes are appended
at 57-71, including aggregate value-copy support, scoped projections and local
cleanup; previous opcode encodings and
serialized semantic-type discriminants are unchanged. Existing modules remain
readable by the updated runtime; recompile them to emit value-copy instructions.
An older runtime cannot execute the new instructions. Recompile modules to gain
owner-backed borrows and scoped collection guards; old bytecode retains its
original lowering. No native C ABI layout or version changes: retained values
travel as existing opaque invocation handles (`Other`, or `Foreign` for packaged
protocol receivers). Foreign-handle extraction validates the current owner.
Foreign protocol methods returning references must declare `&P`, not `ref<P>`;
scoped views cannot be returned. Their existing `Foreign` return descriptor
requires an owned foreign cell (or an already-managed retained reference), which
is normalized without changing identity. A bare unowned pointer is rejected.

## Managed protocol bridge contract

Ordinary native, foreign and script-interface parameters/results may declare
`&T` / `&P`; a box is not required merely to retain an object. Existing box
construction and box-typed APIs remain supported. An owned carrier returned by
`Context::alloc_foreign` or C `make_foreign_owned` is normalized for a declared
retained result without allocating another cell. `NativeType::ManagedReference`
also normalizes an owned box returned by its Rust callback. Existing C native
signatures can continue using `Foreign`; no C ABI additions are necessary.

SAM closure literals at an expected `&P` site use an internal owned cell, just
like the existing `box<P>` elaboration. `box<T> -> &P` and `&T -> &P` preserve the
original location when `T` declares conformance; an explicit cast also supports
structural conformance. Bare values do not implicitly gain retained storage:
use `&Point(...)` for a fresh value, or `&place` for an existing mutable place.
There is no reverse `&P -> box<P>` conversion.

The public Rust bridge APIs are on `interpreter::context::Context` and return
`Result<_, RuntimeError>`:

| API | Contract |
| --- | --- |
| `retain_reference(&Data) -> Result<Data, _>` | Validate an existing retained reference or reduce an owned box to one. Preserve owner, fixed-field projection, retention capability and packaged dispatch; do not copy/rebox the referent. |
| `inspect_protocol_value(&Data) -> Result<ProtocolValue, _>` | Resolve the current payload and validate ownership/runtime. Return `Foreign { type_tag: String, handle: i64 }` or `Script { concrete_type_id: u32, origin_module_idx: u32, foreign_type_tags: Vec<String> }`. Foreign handles are opaque host tokens, not pointers. Script tags list the concrete type's declared foreign conformances. |
| `root_value(Data) -> Result<RootedValue, _>` | Retain the exact value, including its projection and protocol metadata, past the current host call. |
| `call_proto_method(Data, &str, Vec<Data>) -> Result<Option<Data>, _>` | Invoke a script or foreign method on that exact retained value. Resolve the owner at call time, normalize retained foreign results, and protect results during a surrounding native invocation. |
| `foreign_method_argument_count(&str, u32) -> Result<usize, _>` | Reflect the number of explicit arguments for `(type_tag, slot)`, excluding the receiver. |
| `foreign_method_argument_tags(&str, u32) -> Result<Vec<Option<String>>, _>` | Reflect declared foreign protocol tags in argument order, excluding self. Unwrap direct capability/nullable wrappers; non-protocol arguments, including collections, have `None`. |

`ProtocolValue` is exported from `interpreter::context`. Reflection slots are
the zero-based declaration slots already passed to foreign dispatchers, before
any host-specific vtable prefix. Missing or conflicting metadata is an error.
Dispatchers can therefore pop exactly the declared arguments rather than scan
for a matching receiver (which is ambiguous for same-interface arguments).
Declared argument tags, not the first conformance of a dynamic implementation,
select the expected interface when an object implements multiple protocols.

Root the original reference, not `StructRef`, a resolved foreign handle, or a
copied/reboxed target. Each use must resolve it anew: a fixed-field reference
observes both field replacement and same-type parent replacement after its
creator returns. `push_proto_method` plus `resume` remains the script-frame API;
`call_proto_method` additionally handles foreign carriers, uses the same
dispatcher stack ABI, and restores temporary frames on reported errors.
Returned exceptions retain the existing `Data::Exception` convention; runtime
failures are `Err`. Results held after a host invocation still need an explicit
root. Rooting and capability conversion do not acquire an extra foreign ownership
token or call a native retain function: the owning carrier is finalized once
when no roots reach it. A native bridge that separately retains a COM/interface
token must balance that retain itself.

Do not cache a raw native pointer in place of a projected `&P`. A bridge that
exports such an object to native code must proxy calls through the rooted value.
If that bridge cannot generate the required interface proxy, it must report
the unsupported interface instead of snapshotting/reboxing the target. Existing
direct native ownership contracts remain available via explicit owned boxes.

Legacy box handles retain their existing fields and C representation. Their
generation stamps are now process-unique, so even equal slot indices in two
runtimes cannot alias through the checked adapters. Generation zero is invalid;
stamps are opaque and must not be manufactured. The finite `u32` generation
space never wraps: allocation explicitly fails by panic if it is exhausted.
Managed references additionally carry their explicit runtime identity.

## Callbacks

`Runtime::root_callback` validates and roots a closure as a `CallbackHandle`.
Native functions can capture this handle and invoke it through their supplied
`&mut Context`, including re-entrant invocation while an outer script call is
suspended.

Callback invocation reports the same returned/threw/trapped outcome categories
as top-level script calls.

## Runtime shutdown

Embedders that load dynamic native extensions must call
`Runtime::shutdown()` before discarding the runtime. Shutdown is idempotent and
invokes optional extension hooks in reverse load order while the interpreter
context remains alive. After each successful hook, the runtime removes that
extension's registered callbacks and userdata before unloading its library.

A shutdown error identifies the extension and intentionally keeps the unsafe
library and its host context alive. Calls, module loads, roots, and extension
loads are rejected after shutdown starts. `Drop` attempts the same sequence as
a safety fallback, but explicit shutdown is required when the caller needs to
report an error.
