//! Regression coverage for cross-module generics.
//!
//! Two independent breakages were found while auditing `language-gaps.md` #25:
//!
//! 1. `lib.identity<int>(4)` did not parse as a call — `parse_expression_suffix`
//!    only attempted turbofish type arguments after a bare identifier, so once
//!    `lib.identity` had become a `FieldAccess` the `<` / `>` were parsed as
//!    comparison operators.
//! 2. `lib.identity(4)` mis-typed — none of the three cross-module call paths
//!    inspected `type_parameters` or monomorphized, so an unbound `T` was
//!    treated as a concrete unresolved type.

use p7::InMemoryModuleProvider;
use p7::interpreter::context::{Context, Data};

fn run_entry(user: &str, modules: &[(&str, &str)]) -> Data {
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

const GENLIB: &str = r#"
pub fn identity<T>(v: T) -> T { v }

pub let BUMP: int = 100;

pub fn bumped<T>(v: T) -> int { BUMP }

pub struct Holder(pub n: int) {
    pub fn pick<T>(ref self, v: T) -> T { v }
}
"#;

#[test]
fn xmod_generic_call_with_turbofish() {
    let user = r#"
import genlib;
pub fn entry() -> int { genlib.identity<int>(4) }
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(4));
}

#[test]
fn xmod_generic_call_with_inferred_type_argument() {
    let user = r#"
import genlib;
pub fn entry() -> int { genlib.identity(5) }
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(5));
}

#[test]
fn xmod_generic_two_instantiations() {
    let user = r#"
import genlib;
pub fn entry() -> int {
    let a: int = genlib.identity<int>(4);
    let b: float = genlib.identity<float>(2.5);
    if b > 2.0 { a + 1 } else { a }
}
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(5));
}

#[test]
fn xmod_generic_body_resolves_in_its_defining_module() {
    // The generic body names a module-level `let` that only exists in `genlib`.
    let user = r#"
import genlib;
pub fn entry() -> int { genlib.bumped<int>(1) }
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(100));
}

#[test]
fn xmod_generic_method_call() {
    let user = r#"
import genlib;
pub fn entry() -> int { let h = genlib.Holder(1); h.pick<int>(7) }
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(7));
}

#[test]
fn qualified_less_than_is_still_a_comparison() {
    // The turbofish relaxation must not swallow ordinary comparisons.
    let user = r#"
import genlib;
pub fn entry() -> int {
    let h = genlib.Holder(1);
    let n: int = 3;
    if h.n < n { 1 } else { 0 }
}
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(1));
}

#[test]
fn xmod_generic_instantiated_at_a_function_type() {
    // The instantiation request renders its type arguments back into parsed
    // types (`type_to_parsed_type`) so the *defining* module can resolve them.
    // Function types used to stringify into an identifier no scope defines —
    // `specs/language-gaps.md` #27.
    let user = r#"
import genlib;
pub fn entry() -> int {
    let f = genlib.identity<fn(int) -> int>((x: int) => x + 1);
    f(41)
}
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_function_type_arities_do_not_collide() {
    // Two instantiations differing only in the shape of their function type
    // argument must produce two distinct requests (the request key is built
    // from the rendered parsed types).
    let user = r#"
import genlib;
pub fn entry() -> int {
    let f = genlib.identity<fn(int) -> int>((x: int) => x + 1);
    let g = genlib.identity<fn(int, int) -> int>((x: int, y: int) => x + y);
    f(1) + g(10, 30)
}
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_instantiated_at_a_tuple_type() {
    let user = r#"
import genlib;
pub fn entry() -> int {
    let t = genlib.identity<(int, int)>((40, 2));
    t.0 + t.1
}
"#;
    assert_eq!(run_entry(user, &[("genlib", GENLIB)]), Data::Int(42));
}
