//! `int` / `float` coercion boundaries (spec §15.1.2).
//!
//! Implicit `int -> float` promotion is permitted *only* "in
//! arithmetic/comparison". `types_compatible` used to grant it at every
//! checking site as well — and codegen emitted the integer unchanged, so a raw
//! `Data::Int` reached a `float` slot and only failed later, wherever the
//! runtime first inspected the value:
//!
//! ```text
//! Runtime error: display.float expected float, found Int(3)
//! ```
//!
//! Return sites were the one place that rejected it, which is why
//! `tests/test_basic_operations.p7` failed on a `pub x: float = 0` field
//! default (defaults compile to a thunk, i.e. a return site) while the far more
//! dangerous silent acceptances went unnoticed.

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

// --- rejected: every checking site --------------------------------------

#[test]
fn int_is_rejected_at_an_annotated_binding() {
    let msg = err(r#"fn main() -> int { let x: float = 3; 0 }"#);
    assert!(msg.contains("float"), "{}", msg);
}

#[test]
fn int_is_rejected_as_a_float_argument() {
    let msg = err(r#"
fn take(x: float) -> int { 0 }
fn main() -> int { take(3) }
"#);
    assert!(msg.contains("float"), "{}", msg);
}

#[test]
fn int_is_rejected_as_a_float_struct_field() {
    let msg = err(r#"
struct V(pub x: float);
fn main() -> int { let v = V(3); 0 }
"#);
    assert!(msg.contains("float"), "{}", msg);
}

#[test]
fn int_is_rejected_as_a_float_field_default() {
    // The case that surfaced the inconsistency: defaults compile to a thunk,
    // so they were checked as a return site while direct initialization was
    // not.
    let msg = err(r#"
struct V(pub x: float = 0);
fn main() -> int { let v = V(); 0 }
"#);
    assert!(msg.contains("float"), "{}", msg);
}

#[test]
fn int_is_rejected_as_a_float_array_element() {
    let msg = err(r#"fn main() -> int { let xs: array<float> = [0, 1]; 0 }"#);
    assert!(msg.contains("float"), "{}", msg);
}

#[test]
fn int_is_rejected_at_a_return_site() {
    let implicit = err(r#"
fn g() -> float { 0 }
fn main() -> int { 0 }
"#);
    assert!(implicit.contains("float"), "{}", implicit);

    let explicit = err(r#"
fn g() -> float { return 0; }
fn main() -> int { 0 }
"#);
    assert!(explicit.contains("float"), "{}", explicit);
}

// --- accepted: explicit casts and arithmetic/comparison ------------------

#[test]
fn an_explicit_cast_converts() {
    let src = r#"
fn take(x: float) -> string { f"{x}" }
fn main() -> int {
    let a: float = 3 as float;
    take(a).len_bytes() + take(4 as float).len_bytes()
}
"#;
    // "3" and "4" render through `display.float`, which would trap on an
    // unconverted `Data::Int`.
    assert!(matches!(run_ok(src), Data::Int(_)));
}

#[test]
fn arithmetic_promotion_still_works() {
    let src = r#"
fn main() -> int {
    let x = 1 + 2.5;
    if x > 3.4 { 1 } else { 0 }
}
"#;
    assert_eq!(run_ok(src), Data::Int(1));
}

#[test]
fn comparison_promotion_still_works() {
    let src = r#"
fn main() -> int {
    if 1 < 2.5 { 1 } else { 0 }
}
"#;
    assert_eq!(run_ok(src), Data::Int(1));
}

#[test]
fn float_literals_are_unaffected() {
    let src = r#"
struct V(pub x: float = 0.0, pub y: float = 1.5);
fn take(v: float) -> float { v }
fn main() -> int {
    let v = V();
    let z: float = 2.5;
    if take(v.y) + z > 3.9 { 1 } else { 0 }
}
"#;
    assert_eq!(run_ok(src), Data::Int(1));
}
