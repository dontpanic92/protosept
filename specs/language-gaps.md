# Protosept Language Gaps

Tracked findings from building NaviText, the yaobow UI scripts, and other
real-world usage. Open items are listed first, grouped by impact; resolved items
are collapsed into a one-line index at the bottom so that existing `#N`
references from code comments still resolve.

**Item numbers are stable and never reused** — several are cited from source
comments (`p7/src/bytecode/codegen/*.rs`, `radiance_scripting/scripts/im.p7`).

Last updated: 2026-08-03 (every open item below re-verified against `p7-cli`
on that date; #5, #27, #29, #30, #31 and #32 resolved the same day; #32a filed
the same day)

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

### LOW

#### 3. No type aliases
`box<array<string>>` / `refmut<array<string>>` recur across signatures; a
`type Lines = box<array<string>>;` would improve readability. `type` is not a
keyword today (`Unexpected token: Identifier("Lines")`).

#### 7. No `int.to_string()` / `int.display()`
`n.to_string()` fails with `Function not found: Int.to_string`. The only
int→string conversion is interpolation (`f"{n}"`), which is awkward when
building strings programmatically.

#### 32a. No expected-type propagation into `if` branches
Residual limitation of the resolved #32: branch types are compared by identity,
so a widening that would be legal at a checking site has to be written out in
each branch.

```p7
let some: ?int = 7;
if c { some } else { 1 }            // ERROR: ?int vs int
if c { some } else { let n: ?int = 1; n }   // OK

let s: box<Shape> = box(Sq(3));
if c { s } else { box(Tri(5)) }    // ERROR: box<Shape> vs box<Tri>
```

Both used to be *accepted* and then miscompiled — no `WrapNullable` and no
proto boxing was emitted for the second branch, so they failed at runtime
("Comparison on nullable value", "Expected ProtoBoxRef ... found BoxRef").
Rejecting them is strictly better, but the real fix is to push the expected
type into both branches (`generate_expression_with_expected_type`) so the
conversion is emitted where it belongs. `generate_if` takes no expected type
today.

A checking context still widens the `if` as a whole, so
`let x: ?int = if c { 1 } else { 2 };` works.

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
| 29 | Generic *types* across module boundaries — construction, methods, static methods, field defaults and proto dispatch. A generic's method bodies and default expressions name its defining module's symbols, so the importer requests the instantiation from that module (`xgeneric::GenericTypeRequest`), which materializes the type with *all* its methods, and then imports the concrete result. Construction previously read the qualifier as a generic *function* and reported `Function not found: Wrapper<int>` | `p7/tests/xmodule_generic_types.rs` |
| 31 | Implicit `int -> float` restricted to arithmetic/comparison as spec §15.1.2 says. It had been granted at every checking site *without emitting a conversion*, so `let a: float = 3`, `V(3)`, `array<float> = [0, 1]` and `take(3)` left a raw `Data::Int` in a `float` slot and failed later (`display.float expected float, found Int(3)`). Return sites were the only ones rejecting it, which is why a `float` field default of `0` failed to compile | `p7/tests/int_float_coercion.rs` |
| 32 | `if` branch typing enforced per spec §9.2. `generate_if` used to fall through to `unit` when the branches disagreed or when there was no `else`, so a mismatch surfaced as a bogus "implicit return value of type unit" at the enclosing function (or silently, for `let x = if c { 1 } else { "s" }`), and a value-producing `if` without `else` leaked a stack slot per execution — `generate_expression_statement` only pops when the *static* type is non-unit. Branch types are now compared by identity: the widenings `types_compatible` allowed (`T` -> `?T`, `box<Concrete>` -> `box<Proto>`) need a conversion this single pass cannot emit into an already-emitted branch, and accepting them miscompiled to runtime failures. A checking context still widens the `if` as a whole. `match` arm mismatches now name types readably instead of `Primitive(Int) != Primitive(String)` | `p7/tests/if_expression_typing.rs` |
| 28 | Generics usable across module boundaries — qualified turbofish parsing plus instantiation requested from the defining module (see #28a) | `p7/tests/xmodule_generics.rs` |
| — | Mutability model: `ref<T>` / `refmut<T>`, value-type interior mutation without `box`, value-array mutation | `p7/tests/ref_mutability.rs`, `p7/tests/value_array_mutation.rs`, `tests/test_ref_mut_self.p7`, `tests/test_proto_ref_mut_self.p7` |
| — | Retained `&T` locations, fixed-field identity, owner tracing, capability reduction, independent Copy storage, and guarded nonescaping collection-element views | `p7/tests/managed_references.rs`, `p7/tests/managed_gc.rs`, `p7/tests/borrowed_escape.rs`, `p7/tests/copy_proto.rs` |
