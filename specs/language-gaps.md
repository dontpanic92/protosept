# Protosept Language Gaps

Tracked findings from building NaviText and other real-world usage.
Items are removed once fixed; new items added as discovered.

Last updated: 2026-07-31

---

## Resolved

### 25. Default-value expressions didn't survive a module import — RESOLVED
**Status: shipped.** A field/parameter default used to be stored as an **AST
expression** in the defining module and spliced verbatim into the *call site* by
`process_arguments` (`p7/src/bytecode/codegen/args.rs`), where it was then
generated in the **caller's** scope. Only literals resolved there; anything
naming a symbol failed:

```p7
// in module `lib`
pub struct[Copy] Color(pub r: float, pub g: float, pub b: float, pub a: float = 1.0) {
    pub WHITE = Self(1.0, 1.0, 1.0, 1.0);
}
pub struct Text(content: string, color: Color = Color.WHITE);

// in any consuming module
lib.Text("hi")     // FunctionNotFound / VariableNotFound before the fix
```

Each default is now compiled **once, in its defining module**, into a synthetic
zero-argument *thunk* registered at that module's root scope
(`p7/src/bytecode/codegen/defaults.rs`). `process_arguments` returns
`ArgSlot::Provided | ArgSlot::Default(thunk)` instead of splicing AST, and an
omitted argument lowers to a `Call` (same module) or `CallExternal` (cross
module). Because thunks are ordinary functions, defaults now also survive module
serialization — the `#[serde(skip)]` AST never did.

Two related bugs were fixed by the same change, both of which reproduced in a
**single-module** compile (contradicting this entry's earlier claim that all
three forms worked there):

* A `fn` **parameter** default naming a module-level `let` failed
  (`Variable not found`), because `register_function_signature` validated
  defaults *before* module-level bindings were registered.
* A field or parameter default naming an **associated constant**
  (`= Color.WHITE`) failed (`Function not found`), because defaults were
  validated before struct/enum method signatures were registered.

Default expressions are now checked and compiled in a new **pass 1c**, after
module bindings (pass 1a-bis) and method signatures (pass 1b-method-sigs), so a
default may name either regardless of declaration order.

`radiance_scripting`'s `ui.p7` `Text` / `TextButton` carry
`color: Color = Color.WHITE` again. Regression coverage:
`p7/tests/xmodule_defaults.rs`, `p7/tests/default_values.rs`,
`yaobow/yaobow/tests/pal3_start_menu_ui_compile.rs`.

### 28. Generics were unusable across a module boundary — RESOLVED
**Status: shipped.** Two independent breakages, both found while fixing #25:

1. **Parser.** `lib.identity<int>(4)` did not parse as a call.
   `parse_expression_suffix` only attempted turbofish type arguments when the
   accumulated expression was a bare `Expression::Identifier`, so once
   `lib.identity` had become a `FieldAccess` the `<` / `>` were parsed as
   comparison operators (`Variable not found: lib`).
2. **Codegen.** `lib.identity(4)` mis-typed with
   `argument type int != parameter type unit`: none of the three cross-module
   call paths (`try_generate_module_call`,
   `generate_external_static_method_call`, and the external fallback in
   `generate_struct_instance_method_call`) looked at `type_parameters` or called
   `monomorphize_function`, so an unbound `T` was treated as a concrete
   unresolved type.

A turbofish is now accepted after a qualified path
(`Expression::QualifiedGenericInstantiation`), committed only when the closing
`>` is immediately followed by `(` so `h.n < n` stays a comparison.

Monomorphizing an imported generic in the *caller's* module would regenerate the
body against the caller's scope — the same bug class as #25. Instead the
importer **requests** an instantiation from the defining module
(`p7/src/bytecode/codegen/xgeneric.rs`): the request is recorded in a registry
shared by every generator in the compilation, the defining module is recompiled
with the accumulated request set, and the monomorphized function is exported
under a root-scope `$generic$…` alias that the call site reaches with
`CallExternal`. Recompilation only appends symbols/functions/types, so ids
already mapped into an importer stay valid, and `generate` rebuilds
`Module::imported_modules` from the shared compiled-module cache so every
embedded copy is the final one.

Type arguments may be inferred (`lib.identity(5)`) under the same narrow rule as
the same-module path — every parameter must name a type parameter directly —
otherwise an explicit turbofish is required. Generic *methods* on imported types
(`h.pick<int>(7)`) are monomorphized inside their type's scope so `Self`
resolves. Regression coverage: `p7/tests/xmodule_generics.rs`.

**Known limitation:** a type argument naming a type from a *third* module is
rendered by qualified name into the defining module's namespace, so it only
resolves if that module also imports it.

### Mutability model: `ref<T>` / `refmut<T>` + value-type interior mutation
**Status: shipped.** Borrows are now two-strength: `ref<T>` is a **read-only** view and
`refmut<T>` is a **mutable** view (receivers `ref self` / `refmut self`). Writing through
a `ref<T>` is rejected. Interior mutation of a **value** struct or array no longer
requires `box`: it is gated on the place being mutable (a `let mut` binding, a `box`, or
a `refmut`). `box<T>` now means identity/sharing/escape only. `let mut` **local** slots
are addressable (`ref`/`refmut`); `let mut` module-level bindings remain non-addressable.
Value arrays support `xs[i] = v`, `push`, `pop`, `insert`, `remove`, `clear` on a
`let mut` local (copy-on-write with store-back); nested/handle-rooted value arrays still
use `box<array<T>>`. Regression coverage: `p7/tests/ref_mutability.rs`,
`p7/tests/value_array_mutation.rs`, `tests/test_ref_mut_self.p7`,
`tests/test_proto_ref_mut_self.p7`.

---

## Open Issues

### 27. `array<fn()>` does not resolve
**Impact: LOW** — An array of zero-argument closures fails to type-check:

```p7
fn run(items: array<fn()>) { for c in items { c(); } }
//  -> TypeNotFound { name: "fn() -> unit" }
```

`array<fn(int)>` works, as does a bare `fn()` parameter, so this is specific to
the *unit-returning, zero-argument* function type appearing as an array element
type — `fn()` normalizes to `fn() -> unit` and that spelling is not found when
resolving the element type.

Encountered while adding a table helper that takes a list of cell-drawing
closures (`radiance_scripting/scripts/im.p7`). The index-driven form
(`fn(int)`) works and is what shipped; heterogeneous cell lists still have to
be written as an explicit `ui.table(...)` body.

### 26. IDL `int` returns did not sign-extend into script — RESOLVED
**Status: shipped.** `push_return` in
`crosscom/runtime/protosept/src/dispatcher.rs` mapped
`(HostReturnTy::Int, RawReturn::Long(v))` straight to `Data::Int(v as i64)`.
IDL `int` is `c_int` (32-bit) while the CIF reads the integer return register
as the wider `c_long`, so only the low 32 bits are meaningful — a negative
return arrived in script zero-extended:

```p7
host.set_press_latch(-1);
host.press_latch()      // -> 4294967295, not -1
```

Every `== -1` sentinel comparison against such a value silently failed, which
surfaces as a mysterious UI bug rather than a type error. The `Bool` arm
immediately below already normalized through `as c_int` for exactly this
reason; the `Int` arm (and the nullable `?int` arm) now do the same.

Affects any IDL method returning a negative `int`. Regression coverage:
`radiance/radiance_scripting/tests/ui_latch_smoke.rs::negative_ints_round_trip_from_the_host`.

### 24. `Copy` proto was documented but not declarable — RESOLVED
**Status: shipped.** `Type::is_copy_treated` had always looked for a `Copy`
conformance, and §6.3 of the spec documented `struct[Copy] ...`, but the proto
was never declared anywhere — so `struct[Copy] Rect(...)` failed with
`TypeNotFound { name: "Copy" }` and there was no way to opt a value aggregate
out of move semantics.

`builtin.p7` now declares `pub proto Copy {}` (a marker; protos have no default
method bodies in v1). This unblocks passing small value aggregates by value more
than once:

```p7
struct[Copy] Rect(pub x: float, pub y: float, pub w: float, pub h: float);
let r = Rect(0.0, 0.0, 2.0, 3.0);
area(r) + area(r)      // UseAfterMove before the fix
```

Move-by-default is unchanged for types that do not opt in. Conformance survives
module import. Regression coverage: `radiance/protosept/p7/tests/copy_proto.rs`.

### 22. `min` / `max` / `clamp` were int-only — RESOLVED
**Status: shipped.** These are now generic over a new builtin static proto
`Ord` (`fn min<T: Ord>(a: T, b: T) -> T`), satisfied implicitly by the
orderable primitives `int`, `float` and `string`. `bool` / `char` / `unit`
are deliberately excluded.

This removes the `if sx < sy { sx } else { sy }` letterbox idiom, which
appeared **9x verbatim** across the UI scripts (`ui.p7` x3,
`openpal3/start_menu.p7` x3, `openpal3/state_menu.p7`,
`openpal4/loading_overlay.p7`, `yaobow_editor/scripts/content_tabs.p7`).

Two supporting compiler changes came with it:

* **Generic intrinsics.** A signature-only `@intrinsic` declaration may now
  carry type parameters. Monomorphization substitutes the signature without
  demanding a body (the parser records an *empty* body rather than `None` for
  intrinsics, so the bodyless check keys off `intrinsic_name`), and the call
  site lowers to the host intrinsic instead of a `Call` to a bodyless symbol.
* **Type-argument inference (narrow v1).** A generic call whose parameters are
  all bare type-parameter names infers its type arguments from the argument
  types, so `min(a, b)` keeps working (it was non-generic before) and reads
  naturally. Structural signatures (`array<T>`, `box<T>`, …) still require an
  explicit turbofish and now say so. See §20.2.1 of the language spec.

Regression coverage: `radiance/protosept/p7/tests/ord_generic.rs`,
`radiance/protosept/tests/test_min_max_clamp.p7`.

### 23. Monomorphized symbols shadowed their generic declaration — RESOLVED
**Status: shipped.** `push_symbol` registers a symbol in the enclosing scope's
`children` map keyed by name, and that entry outlives the matching
`pop_symbol` (which only unwinds `symbol_chain`). Monomorphized functions were
registered under their **base** name, so the first instantiation permanently
overwrote the generic declaration and a second instantiation at a different
type *in the same scope* failed with
`"0 type parameters" / "1 type arguments"`:

```p7
let a = identity<int>(4);
let b = identity<float>(2.0);   // ERROR before the fix
```

Monomorphized symbols are now named by their mangled `foo<int>` form. Callers
reach them via the returned `symbol_id` or by scanning for the qualified name,
so nothing depended on the base-name entry. This affected ordinary user
generics, not just the builtin ones. Regression coverage:
`p7/tests/ord_generic.rs::user_generic_two_instantiations_in_one_scope`.


### 1. Box dereference rejected for non-primitive types
**Impact: MEDIUM** — `*box<array<T>>` fails at compile time ("only primitive types
supported"). Inconsistent: `boxed.len()` and `boxed[i]` work (auto-borrow handles it),
but explicit `*boxed` doesn't. This blocks patterns like `(*boxed)[i]`.

**Workaround:** `boxed[i]` works directly (compiler special-cases indexing on
boxed arrays). Method calls also work via auto-borrow.

### 2. No `for` loop with index — RESOLVED (array form)
**Status: shipped (`for x in arr`, `for i, x in arr`).** See the “Iteration”
section of `protosept-language.md`. The element binding is by value when the
element type is Copy-treated and `ref<T>` otherwise (matching the existing
`let t = ref(self.tabs[i]);` idiom). Length is snapshotted at loop entry, so
mid-loop pushes are not visited. Iterating over a `box<...>`/`ref<...>` array
unwraps one layer automatically.

Range form (`for i in 0..n`) is still open — see item #6.

### 3. No type aliases**Impact: LOW** — `box<array<string>>` / `refmut<array<string>>` appear repeatedly in
function signatures. A `type Lines = box<array<string>>` would improve readability
significantly.

### 4. No `match` on integers reliably — RESOLVED
**Impact: LOW** — Spec §9.6 `match` on int / bool / enum is now fully
supported and verified end-to-end:

- Trailing comma after the last arm is optional.
- `true` / `false` literal patterns parse and run.
- Bare identifier patterns (`n => ...`) bind to the scrutinee (irrefutable).
- Non-exhaustive matches are rejected at compile time with a clear
  `Non-exhaustive match on <T>: ...` error.
- Or-patterns `p1 | p2 | ...` are supported for literal / unit-variant
  alternatives in `match` and `try ... else` arms (v1: no bindings or
  destructuring inside an alternative); they participate in exhaustiveness
  (e.g. `true | false` for `bool`, all-variants for enums).

Regression coverage lives in
`radiance/protosept/p7/tests/match_int_enum.rs`.

### 5. No `+=`, `-=`, `*=` compound assignment
**Impact: MEDIUM** — Mutable variable updates require repeating the variable name:
```p7
cursor_col = cursor_col + 1;  // instead of cursor_col += 1;
```
Very common pattern in the editor event loop.

### 6. No `for` loop over ranges — RESOLVED
**Status: shipped.** `builtin.Range(start, end)` (half-open) and
`builtin.RangeIncl(start, end)` (closed) are first-class iterables in
the builtin package; both conform to `Iterable` and produce a fresh
`Iterator` from `.iter()`. `for i in builtin.Range(0, n) { ... }` is the
canonical counting loop. The `builtin` module symbol is auto-imported,
so no explicit `import builtin;` line is needed.

### 7. No `int.to_string()` / `int.display()` method
**Impact: LOW** — Cannot convert int to string except via string interpolation
`f"{n}"`. A direct `n.to_string()` or `n.display()` method would be useful
for building strings programmatically.

### 20. No default parameter values — RESOLVED
**Status: shipped.** Default values are supported on **both function
parameters** (`fn f(on: int = 1)`) **and record-struct fields**
(`struct Text(content: string, color: int = WHITE, size: float = 12.0)`).
Omitted trailing arguments — positionally (`Text("hi")`) or by name
(`Text(content = "hi")`) — fall back to the default expression, which may
reference module-level constants. Regression coverage:
`radiance/protosept/p7/tests/default_values.rs`.

### 21. No implicit auto-boxing of bare values to `box<P>` — RESOLVED
**Status: shipped.** At checking-context sites (array-literal elements,
annotated `let`, argument passing, returns) a bare struct/enum *value* whose
type declares conformance to proto `P` now auto-boxes to `box<P>`. This lets
declarative widget children be written `children = [Text(...), Button(...)]`
for an `array<box<Element>>` parameter without an explicit `box(...)` per
element. Unlike the spec's reinterpreting `box<T> -> box<P>` coercion (§18.5),
this allocates a fresh box for the temporary. A non-conforming bare value at a
`box<P>` site is now a compile-time type error (previously a silent
miscompile). Regression coverage:
`radiance/protosept/p7/tests/array_autobox_proto.rs`.

