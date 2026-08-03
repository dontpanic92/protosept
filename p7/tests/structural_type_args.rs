//! Regression coverage for structural types used as *type arguments*
//! (`specs/language-gaps.md` #27).
//!
//! Generic substitution runs in the parsed-AST domain, so every concrete type
//! argument round-trips `semantic::Type -> ast::Type -> semantic::Type` via
//! `type_to_parsed_type` / `substitute_parsed_type` / `get_semantic_type`.
//! That conversion used to fall back to stringifying anything it did not have
//! an explicit arm for into a bare identifier, which no scope defines — so the
//! type resurfaced as `TypeNotFound` at line 0 column 0.
//!
//! The symptom was recorded as "`array<fn(..)>` does not resolve", but it hit
//! every unhandled variant: function types, tuples, maps, `refmut<T>` and
//! generic protos, both as array elements (where the builtin `array<T>` method
//! dispatch substitutes `T -> element_type`) and as explicit type arguments of
//! user generics. Plain indexing (`xs[0]`) never went through substitution,
//! which is why it kept working while `xs.len()` / `for x in xs` did not.

use p7::compile_and_run;
use p7::interpreter::context::Data;

fn run_ok(src: &str) -> Data {
    compile_and_run(src.to_string(), "main").expect("compile + run")
}

// --- array<fn(..)> : the reported case ----------------------------------

#[test]
fn array_of_closures_supports_len() {
    let src = r#"
fn main() -> int {
    let xs: array<fn(int) -> int> = [(x: int) => x + 1, (x: int) => x + 2];
    xs.len()
}
"#;
    assert_eq!(run_ok(src), Data::Int(2));
}

#[test]
fn array_of_closures_supports_index_and_call() {
    let src = r#"
fn main() -> int {
    let xs: array<fn(int) -> int> = [(x: int) => x + 1];
    let f = xs[0];
    f(41)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn array_of_closures_supports_for_in() {
    let src = r#"
fn main() -> int {
    let xs: array<fn(int) -> int> = [(x: int) => x + 1, (x: int) => x + 2];
    let mut sum = 0;
    for f in xs {
        sum = sum + f(10);
    }
    sum
}
"#;
    assert_eq!(run_ok(src), Data::Int(23));
}

#[test]
fn array_of_closures_supports_push_and_pop() {
    let src = r#"
fn main() -> int {
    let mut xs: array<fn(int) -> int> = [];
    xs.push((x: int) => x * 2);
    xs.push((x: int) => x * 3);
    let popped = xs.pop();
    let f = popped!;
    xs.len() + f(10)
}
"#;
    assert_eq!(run_ok(src), Data::Int(31));
}

#[test]
fn array_of_closures_as_function_parameter() {
    // The motivating shape: a helper taking a list of cell-drawing closures
    // (see `radiance_scripting/scripts/im.p7`).
    let src = r#"
fn run_all(items: array<fn(int) -> int>, arg: int) -> int {
    let mut sum = 0;
    for f in items {
        sum = sum + f(arg);
    }
    sum
}

fn main() -> int {
    run_all([(x: int) => x + 1, (x: int) => x + 2, (x: int) => x + 3], 10)
}
"#;
    assert_eq!(run_ok(src), Data::Int(36));
}

#[test]
fn array_of_unit_returning_closures() {
    // `fn()` normalizes to `fn() -> unit`; that spelling was the one quoted in
    // the original gap report.
    let src = r#"
fn main() -> int {
    let hits = box([0, 0]);
    let xs: array<fn()> = [() => { hits.set(0, 1); }, () => { hits.set(1, 10); }];
    for f in xs {
        f();
    }
    hits[0] + hits[1]
}
"#;
    assert_eq!(run_ok(src), Data::Int(11));
}

// --- other structural element types -------------------------------------

#[test]
fn array_of_tuples_supports_methods() {
    let src = r#"
fn main() -> int {
    let xs: array<(int, int)> = [(1, 2), (3, 4), (5, 6)];
    xs.len()
}
"#;
    assert_eq!(run_ok(src), Data::Int(3));
}

#[test]
fn array_of_maps_supports_methods() {
    let src = r#"
fn main() -> int {
    let a = {1: 10, 2: 20};
    let b = {3: 30};
    let xs = [a, b];
    xs.len()
}
"#;
    assert_eq!(run_ok(src), Data::Int(2));
}

#[test]
fn array_of_generic_proto_boxes_supports_methods() {
    let src = r#"
proto Iter<T> { fn next(box self) -> ?T; }

pub struct[Iter<int>] Counter(pub cur: int) {
    pub fn next(box self) -> ?int {
        let v: ?int = self.cur;
        self.cur = self.cur + 1;
        v
    }
}

fn main() -> int {
    let xs: array<box<Iter<int>>> = [box(Counter(7)), box(Counter(0))];
    let mut it = xs[0];
    let first = it.next();
    xs.len() + first!
}
"#;
    assert_eq!(run_ok(src), Data::Int(9));
}

#[test]
fn array_of_nested_closure_arrays() {
    let src = r#"
fn main() -> int {
    let inner: array<fn(int) -> int> = [(x: int) => x + 1];
    let outer: array<array<fn(int) -> int>> = [inner];
    let row = outer[0];
    outer.len() + row.len()
}
"#;
    assert_eq!(run_ok(src), Data::Int(2));
}

// --- structural types as explicit type arguments of user generics --------

#[test]
fn generic_struct_field_typed_by_a_function_type() {
    let src = r#"
struct Wrapper<T>(pub v: T);

fn main() -> int {
    let w = Wrapper<fn(int) -> int>((x: int) => x + 1);
    let f = w.v;
    f(41)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_field_typed_by_a_tuple() {
    let src = r#"
struct Wrapper<T>(pub v: T);

fn main() -> int {
    let w = Wrapper<(int, int)>((40, 2));
    let t = w.v;
    t.0 + t.1
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_function_turbofished_with_a_function_type() {
    let src = r#"
fn identity<T>(v: T) -> T { v }

fn main() -> int {
    let f = identity<fn(int) -> int>((x: int) => x + 1);
    f(41)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_function_instantiated_at_two_distinct_function_types() {
    // Distinct arities must not collide in the monomorphization cache, which
    // keys on the rendered type argument.
    let src = r#"
fn identity<T>(v: T) -> T { v }

fn main() -> int {
    let f = identity<fn(int) -> int>((x: int) => x + 1);
    let g = identity<fn(int, int) -> int>((x: int, y: int) => x + y);
    f(1) + g(10, 30)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

// --- borrowed views stay rejected (spec §7.3) ----------------------------

#[test]
fn array_of_borrowed_views_is_rejected() {
    // `array<ref<T>>` / `array<refmut<T>>` are ERROR because a borrowed view is
    // non-escapable. This used to be masked by the #27 bug: the element type
    // failed to round-trip, so the first array-method call reported a
    // misleading `Type not found: refmut<int>` at line 0 column 0 instead.
    for src in [
        r#"
fn main() -> int {
    let mut a = 1;
    let xs: array<refmut<int>> = [refmut(a)];
    xs.len()
}
"#,
        r#"
fn main() -> int {
    let a = 1;
    let xs: [ref<int>] = [ref(a)];
    xs.len()
}
"#,
    ] {
        let err = compile_and_run(src.to_string(), "main")
            .expect_err("borrowed views must not be array elements");
        let msg = format!("{:?}", err);
        assert!(
            msg.contains("borrowed view"),
            "expected a non-escapable diagnostic, got: {}",
            msg
        );
    }
}
