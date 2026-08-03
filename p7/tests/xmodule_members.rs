//! Coverage for cross-module behaviour that already worked but had no
//! checked-in test, found while auditing `specs/language-gaps.md` #25.
//!
//! These are the neighbours of the paths that *were* broken (default values and
//! generics), so a regression here would be easy to miss.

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

fn compile_err(user: &str, modules: &[(&str, &str)]) -> String {
    let mut provider = InMemoryModuleProvider::new();
    for (name, src) in modules {
        provider.add_module(name.to_string(), src.to_string());
    }
    match p7::compile_with_provider(user.to_string(), Box::new(provider)) {
        Ok(_) => panic!("expected a compile error"),
        Err(e) => format!("{:?}", e),
    }
}

const LIB: &str = r#"
pub enum Dir(Up, Down, Left);

pub struct[Copy] P(pub x: int, pub y: int) {
    pub ORIGIN = Self(0, 0);
    pub fn make(x: int) -> Self { Self(x, x) }
    pub fn sum(ref self) -> int { self.x + self.y }
}
"#;

#[test]
fn xmod_enum_variants_and_match() {
    let user = r#"
import lib;
fn score(d: lib.Dir) -> int {
    match d {
        lib.Dir.Up => 1,
        lib.Dir.Down => 2,
        lib.Dir.Left => 3,
    }
}
pub fn entry() -> int { score(lib.Dir.Down) }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(2));
}

#[test]
fn xmod_match_exhaustiveness_is_enforced() {
    let user = r#"
import lib;
fn score(d: lib.Dir) -> int {
    match d {
        lib.Dir.Up => 1,
        lib.Dir.Down => 2,
    }
}
pub fn entry() -> int { score(lib.Dir.Up) }
"#;
    let err = compile_err(user, &[("lib", LIB)]);
    assert!(
        err.contains("NonExhaustiveMatch") && err.contains("lib.Dir.Left"),
        "unexpected error: {err}"
    );
}

#[test]
fn xmod_associated_constant() {
    let user = r#"
import lib;
pub fn entry() -> int { let o = lib.P.ORIGIN; o.x + 5 }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(5));
}

#[test]
fn xmod_static_associated_function() {
    let user = r#"
import lib;
pub fn entry() -> int { let p = lib.P.make(3); p.sum() }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(6));
}

#[test]
fn xmod_instance_method() {
    let user = r#"
import lib;
pub fn entry() -> int { let p = lib.P(2, 3); p.sum() }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(5));
}
