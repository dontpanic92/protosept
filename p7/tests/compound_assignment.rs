//! Regression tests for compound assignment (language gap #5):
//! `+= -= *= /= %= &= |= ^=` over every place form that plain `=` supports.
//!
//! The lowering is `place = place op expr`, but the place and each of its
//! subexpressions must be evaluated **exactly once** — see the
//! `index_expression_evaluated_once` test.

use p7::{compile, compile_and_run, interpreter::context::Data};

fn run(source: &str) -> Data {
    compile_and_run(source.to_string(), "entry").expect("compile_and_run")
}

fn expect_compile_err(source: &str, needle: &str) {
    let err = compile(source.to_string()).expect_err("expected compile error");
    let msg = format!("{}", err);
    assert!(
        msg.contains(needle),
        "expected error containing {needle:?}, got: {msg}"
    );
}

fn eval_int(body: &str) -> i64 {
    let source = format!("pub fn entry() -> int {{\n{}\n}}\n", body);
    match run(&source) {
        Data::Int(v) => v,
        other => panic!("expected int, got {:?}", other),
    }
}

#[test]
fn arithmetic_operators_on_locals() {
    assert_eq!(eval_int("let mut a = 1; a += 4; a"), 5);
    assert_eq!(eval_int("let mut a = 10; a -= 4; a"), 6);
    assert_eq!(eval_int("let mut a = 3; a *= 7; a"), 21);
    assert_eq!(eval_int("let mut a = 22; a /= 7; a"), 3);
    assert_eq!(eval_int("let mut a = 22; a %= 7; a"), 1);
}

#[test]
fn bitwise_operators_on_locals() {
    assert_eq!(eval_int("let mut a = 12; a &= 10; a"), 8);
    assert_eq!(eval_int("let mut a = 12; a |= 3; a"), 15);
    assert_eq!(eval_int("let mut a = 12; a ^= 10; a"), 6);
}

#[test]
fn rhs_is_a_full_expression() {
    // The right-hand side binds looser than every arithmetic operator, so
    // `a += 2 * 3 + 1` must add 7, not 2.
    assert_eq!(eval_int("let mut a = 1; a += 2 * 3 + 1; a"), 8);
}

#[test]
fn compound_assignment_in_a_loop() {
    assert_eq!(
        eval_int(
            r#"
    let mut total = 0;
    let mut i = 0;
    while i < 5 {
        total += i;
        i += 1;
    }
    total"#
        ),
        10
    );
}

#[test]
fn string_plus_equals_concatenates() {
    let result = run(r#"
pub fn entry() -> string {
    let mut s = "ab";
    s += "cd";
    s += "e";
    s
}
"#);
    assert!(
        matches!(result, Data::String(ref s) if &s[..] == "abcde"),
        "got {:?}",
        result
    );
}

#[test]
fn float_compound_assignment() {
    let result = run(r#"
pub fn entry() -> float {
    let mut f = 1.5;
    f += 2.0;
    f *= 2.0;
    f
}
"#);
    assert!(
        matches!(result, Data::Float(f) if (f - 7.0).abs() < 1e-9),
        "got {:?}",
        result
    );
}

#[test]
fn immutable_local_is_rejected() {
    expect_compile_err(
        "pub fn entry() -> int { let a = 1; a += 1; a }",
        "Cannot assign to immutable variable 'a'",
    );
}

#[test]
fn parameter_is_rejected() {
    expect_compile_err(
        "pub fn entry() -> int { bump(1) } fn bump(n: int) -> int { n += 1; n }",
        "Cannot assign to immutable parameter 'n'",
    );
}

#[test]
fn unknown_variable_is_rejected() {
    expect_compile_err("pub fn entry() -> int { nope += 1; 0 }", "nope");
}

#[test]
fn type_mismatch_is_rejected() {
    expect_compile_err(
        r#"pub fn entry() -> int { let mut a = 1; a += "x"; a }"#,
        "Type mismatch",
    );
}

#[test]
fn module_level_mutable_binding() {
    let result = run(r#"
let mut counter: int = 5;

pub fn entry() -> int {
    counter += 3;
    counter *= 2;
    counter
}
"#);
    assert!(matches!(result, Data::Int(16)), "got {:?}", result);
}

#[test]
fn module_level_immutable_binding_is_rejected() {
    expect_compile_err(
        r#"
let counter: int = 5;
pub fn entry() -> int { counter += 1; counter }
"#,
        "immutable module-level binding 'counter'",
    );
}

#[test]
fn struct_field_through_box() {
    let result = run(r#"
struct P(pub x: int, pub y: int);

pub fn entry() -> int {
    let p = box(P(1, 2));
    p.x += 10;
    p.y *= 5;
    p.x + p.y
}
"#);
    assert!(matches!(result, Data::Int(21)), "got {:?}", result);
}

#[test]
fn struct_field_on_let_mut_value() {
    let result = run(r#"
struct P(pub x: int, pub y: int);

pub fn entry() -> int {
    let mut p = P(1, 2);
    p.x += 10;
    p.y -= 2;
    p.x + p.y
}
"#);
    assert!(matches!(result, Data::Int(11)), "got {:?}", result);
}

#[test]
fn struct_field_on_immutable_value_is_rejected() {
    expect_compile_err(
        r#"
struct P(pub x: int);
pub fn entry() -> int { let p = P(1); p.x += 1; p.x }
"#,
        "not a mutable place",
    );
}

#[test]
fn unknown_field_is_rejected() {
    expect_compile_err(
        r#"
struct P(pub x: int);
pub fn entry() -> int { let mut p = P(1); p.z += 1; p.x }
"#,
        "Unknown field",
    );
}

#[test]
fn boxed_array_element() {
    let result = run(r#"
pub fn entry() -> int {
    let xs = box([1, 2, 3]);
    xs[0] += 10;
    xs[1] *= 4;
    xs[2] -= 3;
    xs[0] + xs[1] + xs[2]
}
"#);
    assert!(matches!(result, Data::Int(19)), "got {:?}", result);
}

#[test]
fn value_array_element_on_let_mut() {
    let result = run(r#"
pub fn entry() -> int {
    let mut xs = [1, 2, 3];
    xs[0] += 10;
    xs[2] |= 4;
    xs[0] + xs[1] + xs[2]
}
"#);
    assert!(matches!(result, Data::Int(20)), "got {:?}", result);
}

#[test]
fn value_array_element_on_let_is_rejected() {
    expect_compile_err(
        "pub fn entry() -> int { let xs = [1, 2, 3]; xs[0] += 1; xs[0] }",
        "not a mutable place",
    );
}

#[test]
fn field_of_boxed_array_element() {
    let result = run(r#"
struct P(pub x: int);

pub fn entry() -> int {
    let ps = box([P(1), P(2)]);
    ps[0].x += 10;
    ps[1].x *= 3;
    ps[0].x + ps[1].x
}
"#);
    assert!(matches!(result, Data::Int(17)), "got {:?}", result);
}

#[test]
fn field_of_value_array_element() {
    let result = run(r#"
struct P(pub x: int);

pub fn entry() -> int {
    let mut ps = [P(1), P(2)];
    ps[0].x += 5;
    ps[0].x
}
"#);
    assert!(matches!(result, Data::Int(6)), "got {:?}", result);
}

#[test]
fn nested_compound_assignments_use_distinct_temps() {
    let result = run(r#"
pub fn entry() -> int {
    let xs = box([1, 2, 3]);
    let ys = box([10, 20, 30]);
    xs[0] += 5;
    ys[2] += xs[0];
    xs[1] += ys[2];
    xs[0] + xs[1] + ys[2]
}
"#);
    // xs[0] = 6, ys[2] = 36, xs[1] = 38
    assert!(matches!(result, Data::Int(80)), "got {:?}", result);
}

#[test]
fn index_expression_evaluated_once() {
    // The index subexpression has a side effect: if the lowering re-generated
    // the place it would run twice and the counter would end at 2.
    let result = run(r#"
let mut calls: int = 0;

fn idx() -> int {
    calls += 1;
    0
}

pub fn entry() -> int {
    let xs = box([100, 2, 3]);
    xs[idx()] += 1;
    calls * 1000 + xs[0]
}
"#);
    assert!(matches!(result, Data::Int(1101)), "got {:?}", result);
}

#[test]
fn base_expression_evaluated_once() {
    let result = run(r#"
let mut calls: int = 0;

fn base(xs: box<array<int>>) -> box<array<int>> {
    calls += 1;
    xs
}

pub fn entry() -> int {
    let xs = box([7, 2, 3]);
    base(xs)[0] += 1;
    calls * 1000 + xs[0]
}
"#);
    assert!(matches!(result, Data::Int(1008)), "got {:?}", result);
}

#[test]
fn compound_assignment_is_not_a_named_argument() {
    expect_compile_err(
        r#"
fn take(n: int) -> int { n }
pub fn entry() -> int { let mut a = 1; take(a += 1) }
"#,
        "compound assignment",
    );
}

#[test]
fn compound_assignment_rejected_in_struct_update() {
    expect_compile_err(
        r#"
struct P(pub x: int);
pub fn entry() -> int { let p = P(1); let q = P(...p, x += 2); q.x }
"#,
        "compound assignment",
    );
}

// ---------------------------------------------------------------------------
// Cross-module module-level bindings (`module.VAR op= expr`)
// ---------------------------------------------------------------------------

fn run_entry_xmod(user: &str, modules: &[(&str, &str)]) -> Data {
    use p7::InMemoryModuleProvider;
    use p7::interpreter::context::Context;

    let mut provider = InMemoryModuleProvider::new();
    for (name, src) in modules {
        provider.add_module(name.to_string(), src.to_string());
    }
    let module = p7::compile_with_provider(user.to_string(), Box::new(provider)).expect("compile");
    let mut ctx = Context::new();
    ctx.load_module(module);
    ctx.push_function("entry", Vec::new());
    ctx.resume().expect("run");
    ctx.stack[0].stack.pop().expect("result")
}

fn compile_err_xmod(user: &str, modules: &[(&str, &str)]) -> String {
    use p7::InMemoryModuleProvider;

    let mut provider = InMemoryModuleProvider::new();
    for (name, src) in modules {
        provider.add_module(name.to_string(), src.to_string());
    }
    match p7::compile_with_provider(user.to_string(), Box::new(provider)) {
        Ok(_) => panic!("expected a compile error"),
        Err(e) => format!("{:?}", e),
    }
}

const COUNTER_LIB: &str = r#"
pub let mut hits: int = 1;
pub let frozen: int = 1;
"#;

#[test]
fn cross_module_mutable_binding() {
    let user = r#"
import lib;
pub fn entry() -> int {
    lib.hits += 4;
    lib.hits *= 3;
    lib.hits
}
"#;
    assert_eq!(run_entry_xmod(user, &[("lib", COUNTER_LIB)]), Data::Int(15));
}

#[test]
fn cross_module_immutable_binding_is_rejected() {
    let user = r#"
import lib;
pub fn entry() -> int { lib.frozen += 1; lib.frozen }
"#;
    let err = compile_err_xmod(user, &[("lib", COUNTER_LIB)]);
    assert!(err.contains("immutable module-level binding"), "got: {err}");
}
