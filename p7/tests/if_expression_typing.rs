//! `if` expression / statement typing (spec §9.2).
//!
//! `generate_if` used to fall through to `unit` whenever the branches
//! disagreed, or whenever there was no `else`. Codegen had already emitted the
//! branches, so a value *was* pushed at runtime while the static type claimed
//! `unit`. Two consequences:
//!
//! - a branch mismatch surfaced far from its cause, as
//!   `declared return type float != implicit return value of type unit` at the
//!   enclosing function — or not at all, for an unconstrained
//!   `let x = if c { 1 } else { "s" }`;
//! - a value-producing `if` without `else` leaked one stack slot per
//!   execution, because `generate_expression_statement` only emits `Pop` when
//!   the *static* type is non-unit.
//!
//! Spec §9.2 already required both rules — the expression form's branches must
//! have identical types, and the statement form's block must be `unit`. A block
//! ending in `return`/`throw` is a `unit` block like any other, so it has to
//! match the opposite branch too; there is no bottom type in v1.

use p7::compile_and_run;
use p7::interpreter::context::Data;

fn run_ok(src: &str) -> Data {
    compile_and_run(src.to_string(), "main").expect("compile + run")
}

fn err(src: &str) -> String {
    match compile_and_run(src.to_string(), "main") {
        Ok(v) => panic!("expected a type error, got {:?}", v),
        Err(e) => format!("{:?}", e),
    }
}

// --- expression form: branches must agree --------------------------------

#[test]
fn mismatched_branches_are_reported_at_the_if() {
    let msg = err(r#"
fn g(c: bool) -> float { if c { 0 } else { 1.5 } }
fn main() -> int { 0 }
"#);
    assert!(
        msg.contains("`if` branch of type int") && msg.contains("`else` branch of type float"),
        "expected a branch-mismatch diagnostic, got: {}",
        msg
    );
    assert!(
        !msg.contains("implicit return value"),
        "the mismatch must not be blamed on the function's return type: {}",
        msg
    );
}

#[test]
fn mismatched_branches_of_unrelated_types_are_rejected() {
    let msg = err(r#"fn main() -> int { let x = if true { 1 } else { "s" }; 0 }"#);
    assert!(
        msg.contains("`if` branch of type int") && msg.contains("`else` branch of type string"),
        "{}",
        msg
    );
}

#[test]
fn a_unit_branch_must_match_a_value_branch() {
    // `{ return 1; }` is a block of type unit, so the `else` has to be unit
    // too — v1 has no bottom type.
    let msg = err(r#"
fn g(c: bool) -> int { if c { return 1; } else { 2 } }
fn main() -> int { 0 }
"#);
    assert!(
        msg.contains("`if` branch of type unit") && msg.contains("`else` branch of type int"),
        "{}",
        msg
    );
}

#[test]
fn matching_branches_still_produce_a_value() {
    let src = r#"
fn g(c: bool) -> int { if c { 1 } else { 2 } }
fn main() -> int { g(true) + g(false) }
"#;
    assert_eq!(run_ok(src), Data::Int(3));
}

#[test]
fn a_checking_context_widens_the_whole_if() {
    // The `if` itself is `int`; the annotated binding widens it to `?int`.
    let src = r#"
fn main() -> int {
    let x: ?int = if true { 1 } else { 2 };
    if x == null { 0 } else { x! }
}
"#;
    assert_eq!(run_ok(src), Data::Int(1));
}

#[test]
fn branch_level_nullable_widening_is_rejected() {
    // Accepted before, and miscompiled: no `WrapNullable` was emitted for the
    // `1`, so the raw int reached a `?int` and blew up at runtime with
    // "Comparison on nullable value".
    let msg = err(r#"
fn g(c: bool) -> ?int {
    let some: ?int = 7;
    if c { some } else { 1 }
}
fn main() -> int { 0 }
"#);
    assert!(
        msg.contains("`if` branch of type ?int") && msg.contains("`else` branch of type int"),
        "{}",
        msg
    );
}

#[test]
fn branch_level_proto_boxing_is_rejected() {
    // Also accepted before, and also miscompiled: the concrete box was never
    // converted to a proto box, so dispatch failed at runtime with
    // "Expected ProtoBoxRef ... found BoxRef".
    let msg = err(r#"
proto Shape { fn area(ref self) -> int; }
pub struct[Shape] Sq(pub n: int) { pub fn area(ref self) -> int { self.n } }
pub struct[Shape] Tri(pub n: int) { pub fn area(ref self) -> int { self.n } }

fn pick(c: bool) -> box<Shape> {
    let s: box<Shape> = box(Sq(3));
    if c { s } else { box(Tri(5)) }
}
fn main() -> int { 0 }
"#);
    assert!(
        msg.contains("`if` branch of type box") && msg.contains("`else` branch of type box"),
        "{}",
        msg
    );
}

#[test]
fn nullable_branches_of_the_same_type_still_work() {
    let src = r#"
fn g(c: bool) -> ?int {
    let some: ?int = 7;
    let none: ?int = null;
    if c { some } else { none }
}

fn main() -> int {
    let v = g(true);
    if v == null { 0 } else { v! }
}
"#;
    assert_eq!(run_ok(src), Data::Int(7));
}

#[test]
fn both_branches_unit_is_still_a_unit_if() {
    let src = r#"
fn main() -> int {
    let mut n = 0;
    if true { n = 1; } else { n = 2; }
    n
}
"#;
    assert_eq!(run_ok(src), Data::Int(1));
}

// --- statement form: no `else` means a unit block ------------------------

#[test]
fn if_without_else_must_have_a_unit_block() {
    // This is the shape that leaked a stack slot per execution.
    let msg = err(r#"fn main() -> int { let a = 1; if true { 99 } a }"#);
    assert!(
        msg.contains("statement form") && msg.contains("type int"),
        "{}",
        msg
    );
}

#[test]
fn if_without_else_cannot_be_used_as_a_value() {
    let msg = err(r#"fn main() -> int { let x = if true { 5 }; 0 }"#);
    assert!(msg.contains("statement form"), "{}", msg);
}

#[test]
fn if_without_else_with_a_unit_block_still_compiles() {
    let src = r#"
fn main() -> int {
    let mut n = 0;
    if true { n = 5; }
    if false { n = 9; }
    n
}
"#;
    assert_eq!(run_ok(src), Data::Int(5));
}

#[test]
fn semicolon_makes_a_value_producing_block_a_statement() {
    // The fix the diagnostic suggests.
    let src = r#"
fn side(n: int) -> int { n }

fn main() -> int {
    let a = 1;
    if true { side(99); }
    a
}
"#;
    assert_eq!(run_ok(src), Data::Int(1));
}

// --- statement position with matching branches still balances the stack --

#[test]
fn value_producing_if_in_statement_position_is_popped() {
    // Both branches agree, so the `if` types as `int` and the discarding
    // statement pops it. Run it in a loop: an unpopped value would accumulate.
    let src = r#"
fn main() -> int {
    let mut n = 0;
    while n < 5 {
        if n > 2 { 1 } else { 2 }
        n = n + 1;
    }
    n
}
"#;
    assert_eq!(run_ok(src), Data::Int(5));
}

// --- match arms report readable types ------------------------------------

#[test]
fn match_arm_mismatch_names_the_types_readably() {
    let msg = err(r#"
fn s() -> string { "x" }
fn g(c: bool) -> int { match c { true => 1, false => s() } }
fn main() -> int { 0 }
"#);
    assert!(
        msg.contains("earlier `match` arm of type int") && msg.contains("this arm of type string"),
        "{}",
        msg
    );
    assert!(
        !msg.contains("Primitive("),
        "types must be spelled, not debug-printed: {}",
        msg
    );
}
