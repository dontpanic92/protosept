//! Regression coverage for `specs/language-gaps.md` #25 and its neighbours:
//! default-value expressions that name a symbol.
//!
//! A default is declared in one module and *used* in another. Before the fix
//! the default was stored as a raw AST fragment and spliced into the **caller's**
//! scope, so anything that named a symbol (a module-level `let`, an associated
//! constant, a constructor call) failed to resolve there.
//!
//! Two of the cases below are not cross-module at all: a `fn` parameter default
//! naming a module-level `let`, and a struct field default naming an associated
//! constant, both failed in a single-module compile because default expressions
//! were validated in an earlier compilation sub-pass than the symbols they name.

use p7::InMemoryModuleProvider;
use p7::compile_and_run;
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

fn run_ok(src: &str) -> Data {
    compile_and_run(src.to_string(), "main").expect("compile + run")
}

// ---------------------------------------------------------------------------
// Single-module ordering regressions
// ---------------------------------------------------------------------------

#[test]
fn fn_param_default_can_name_a_module_level_let() {
    let src = r#"
let TEN: int = 10;
fn add(a: int, b: int = TEN) -> int { a + b }
fn main() -> int { add(5) }
"#;
    assert_eq!(run_ok(src), Data::Int(15));
}

#[test]
fn fn_param_default_can_name_a_module_level_let_declared_after_the_fn() {
    let src = r#"
fn add(a: int, b: int = TEN) -> int { a + b }
let TEN: int = 10;
fn main() -> int { add(5) }
"#;
    assert_eq!(run_ok(src), Data::Int(15));
}

#[test]
fn field_default_can_name_an_associated_constant() {
    let src = r#"
struct[Copy] Color(pub r: int, pub g: int) {
    pub WHITE = Self(9, 9);
}
struct Text(pub content: string, pub color: Color = Color.WHITE);
fn main() -> int { let t = Text("hi"); t.color.r }
"#;
    assert_eq!(run_ok(src), Data::Int(9));
}

#[test]
fn fn_param_default_can_name_an_associated_constant() {
    let src = r#"
struct[Copy] Color(pub r: int, pub g: int) {
    pub WHITE = Self(9, 9);
}
fn red(c: Color = Color.WHITE) -> int { c.r }
fn main() -> int { red() }
"#;
    assert_eq!(run_ok(src), Data::Int(9));
}

// ---------------------------------------------------------------------------
// Cross-module regressions (gaps.md #25)
// ---------------------------------------------------------------------------

const LIB: &str = r#"
pub let WHITE_I: int = 7;

pub struct[Copy] Color(pub r: int, pub g: int) {
    pub WHITE = Self(1, 1);
}

pub struct ByLet(pub a: int, pub b: int = WHITE_I);
pub struct ByConst(pub a: int, pub c: Color = Color.WHITE);
pub struct ByCtor(pub a: int, pub c: Color = Color(5, 5));
pub struct ByLiteral(pub a: int, pub b: int = 3);

pub fn add(a: int, b: int = WHITE_I) -> int { a + b }

pub struct Counter(pub n: int) {
    pub fn add(ref self, delta: int = WHITE_I) -> int { self.n + delta }
}
"#;

#[test]
fn xmod_struct_field_default_naming_a_module_let() {
    let user = r#"
import lib;
pub fn entry() -> int { let x = lib.ByLet(1); x.b }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(7));
}

#[test]
fn xmod_struct_field_default_naming_an_associated_constant() {
    let user = r#"
import lib;
pub fn entry() -> int { let x = lib.ByConst(1); x.c.r }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(1));
}

#[test]
fn xmod_struct_field_default_naming_a_constructor_call() {
    let user = r#"
import lib;
pub fn entry() -> int { let x = lib.ByCtor(1); x.c.r }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(5));
}

#[test]
fn xmod_struct_field_literal_default_still_works() {
    let user = r#"
import lib;
pub fn entry() -> int { let x = lib.ByLiteral(1); x.b }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(3));
}

#[test]
fn xmod_struct_field_default_overridden_at_the_call_site() {
    let user = r#"
import lib;
pub fn entry() -> int { let x = lib.ByLet(1, 42); x.b }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(42));
}

#[test]
fn xmod_struct_field_default_with_named_arguments() {
    let user = r#"
import lib;
pub fn entry() -> int { let x = lib.ByLet(a = 1); x.b }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(7));
}

#[test]
fn xmod_fn_param_default_naming_a_module_let() {
    let user = r#"
import lib;
pub fn entry() -> int { lib.add(5) }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(12));
}

#[test]
fn xmod_method_param_default_naming_a_module_let() {
    let user = r#"
import lib;
pub fn entry() -> int { let c = lib.Counter(1); c.add() }
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(8));
}

#[test]
fn xmod_default_thunk_is_re_evaluated_per_call() {
    // A defaulted aggregate must not be shared between two constructions.
    let user = r#"
import lib;
pub fn entry() -> int {
    let x = lib.ByCtor(1);
    let y = lib.ByCtor(2);
    x.c.r + y.c.r
}
"#;
    assert_eq!(run_entry(user, &[("lib", LIB)]), Data::Int(10));
}
