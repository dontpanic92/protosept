# Protosept Language Gaps

Tracked findings from building NaviText, the yaobow UI scripts, and other
real-world usage. Open items are listed first, grouped by impact; resolved items
are collapsed into a one-line index at the bottom so that existing `#N`
references from code comments still resolve.

**Item numbers are stable and never reused** — several are cited from source
comments (`p7/src/bytecode/codegen/*.rs`, `radiance_scripting/scripts/im.p7`).

Last updated: 2026-08-03 (every open item below re-verified against `p7-cli`
on that date; #5, #27 and #30 resolved the same day; #29 filed the same day)

---

## Open Issues

### MEDIUM

#### 1. Box dereference rejected for non-primitive types
`*box<T>` fails at compile time for any non-primitive `T`:

```p7
let b = box([1, 2, 3]);
(*b)[1]              // Cannot dereference box<[int]> - only primitive types are supported

struct P(pub x: int);
let p = *box(P(5));  // Cannot dereference box<struct(11)> - same error
```

Inconsistent: `b.len()`, `b[i]` and `b.field` all work (auto-borrow handles
them), only the explicit `*` does not.

**Workaround:** rely on auto-borrow — index / call / field-access the box
directly.

### MEDIUM

#### 29. Generic *types* cannot be instantiated across module boundaries
A generic struct or enum declared in another module cannot be constructed at
all — this fails before any method is reachable:

```p7
import lib;                        // pub struct Wrapper<T>(pub v: T) { ... }
let w = lib.Wrapper<int>(41);      // Function not found: Wrapper<int>
```

Generic *functions* cross module boundaries (#28) via the instantiation-request
registry, but generic *type* instantiation has no equivalent path: the
monomorphized type is created in the importer's symbol table, while the
declaration and its methods live in the defining module.

Same-module generic types are fully supported, methods included (see the
Resolved table, #30).

**Workaround:** declare generic types in the module that instantiates them, or
export a non-generic wrapper.

### LOW

#### 3. No type aliases
`box<array<string>>` / `refmut<array<string>>` recur across signatures; a
`type Lines = box<array<string>>;` would improve readability. `type` is not a
keyword today (`Unexpected token: Identifier("Lines")`).

#### 7. No `int.to_string()` / `int.display()`
`n.to_string()` fails with `Function not found: Int.to_string`. The only
int→string conversion is interpolation (`f"{n}"`), which is awkward when
building strings programmatically.

#### 28a. Cross-module generic type arguments from a third module
Residual limitation of the otherwise-resolved #28: a type argument naming a type
from a *third* module is rendered by qualified name into the defining module's
namespace, so it resolves only if that module also imports the type. Since #27
this also covers a third-module type reached *through* a structural type
argument (`fn(third.T)`, `(third.T, int)`, `HashMap<string, third.T>`).

Underlying cause for both: generic substitution runs in the parsed-AST domain,
so every concrete type argument round-trips
`semantic::Type -> ast::Type -> semantic::Type`. Substituting in the semantic
domain directly would remove the round-trip (and this limitation) but touches
every monomorphization path plus the cross-module request registry, which keys
on parsed-type spellings.

---

## Resolved

Fixed and covered by regression tests; retained for reference and for the `#N`
citations in source comments.

| # | Item | Coverage |
| - | ---- | -------- |
| 2 | `for x in arr` / `for i, x in arr` iteration (element by value if Copy-treated, else `ref<T>`; length snapshotted at entry) | `p7/tests/for_in.rs` |
| 4 | `match` on int / bool / enum, or-patterns, compile-time exhaustiveness checking | `p7/tests/match_int_enum.rs` |
| 5 | Compound assignment `+= -= *= /= %= &= |= ^=` over every place form `=` accepts; place subexpressions evaluated exactly once | `p7/tests/compound_assignment.rs`, `tests/test_compound_assign.p7` |
| 6 | Range iteration — `builtin.Range` / `builtin.RangeIncl`, auto-imported | `p7/tests/for_in.rs` |
| 20 | Default values on `fn` parameters and record-struct fields | `p7/tests/default_values.rs` |
| 21 | Implicit auto-boxing of a bare conforming value to `box<P>` at checking-context sites | `p7/tests/array_autobox_proto.rs` |
| 22 | `min` / `max` / `clamp` generic over builtin `Ord`; generic intrinsics; narrow type-argument inference | `p7/tests/ord_generic.rs`, `tests/test_min_max_clamp.p7` |
| 23 | Monomorphized symbols no longer shadow their generic declaration (mangled `foo<int>` names) | `p7/tests/ord_generic.rs` |
| 24 | `Copy` proto is declarable (`struct[Copy] ...`) — marker declared in `builtin.p7` | `p7/tests/copy_proto.rs` |
| 25 | Default-value expressions survive module import — compiled once as thunks in the defining module (new pass 1c) | `p7/tests/xmodule_defaults.rs`, `p7/tests/default_values.rs`, `yaobow/yaobow/tests/pal3_start_menu_ui_compile.rs` |
| 26 | IDL `int` returns sign-extend into script (`crosscom/runtime/protosept/src/dispatcher.rs::push_return`) | `radiance_scripting/tests/ui_latch_smoke.rs` |
| 27 | Structural types (`fn(..)`, tuples, maps, generic protos) usable as type arguments — chiefly `array<fn(..)>`. The recorded diagnosis was wrong: parsing and `get_semantic_type` were always fine; `type_to_parsed_type` stringified any variant it lacked an arm for into an identifier no scope defines, so substitution-driven sites (builtin `array<T>` methods, generic struct/enum/fn monomorphization, cross-module instantiation) failed with `TypeNotFound` at 0:0 while plain indexing worked. The conversion is now total | `p7/tests/structural_type_args.rs`, `p7/tests/xmodule_generics.rs` |
| 30 | Methods on generic structs and enums — instance, `box`/`refmut` receivers, sibling calls, methods with their own type parameters (turbofish or inferred), static/associated methods, and proto conformance (checked at each instantiation rather than at the declaration, where signatures are still placeholders). Monomorphization used to register a *type* but no symbol, and methods live in a symbol's `children`, so every call fell through to the cross-module path and reported `Function not found`. A type parameter is now also usable in *type* position inside a generic body (`let x: T`, `Wrapper<T>(x)`) | `p7/tests/generic_type_methods.rs` |
| 28 | Generics usable across module boundaries — qualified turbofish parsing plus instantiation requested from the defining module (see #28a) | `p7/tests/xmodule_generics.rs` |
| — | Mutability model: `ref<T>` / `refmut<T>`, value-type interior mutation without `box`, value-array mutation | `p7/tests/ref_mutability.rs`, `p7/tests/value_array_mutation.rs`, `tests/test_ref_mut_self.p7`, `tests/test_proto_ref_mut_self.p7` |
