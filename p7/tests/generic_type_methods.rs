//! Methods on generic structs and enums.
//!
//! Monomorphization used to produce a *type* entry and nothing else, but
//! methods live in a symbol's `children` map — so `find_symbol_for_type` found
//! nothing for `Wrapper<int>`, local method resolution was skipped entirely,
//! and the call fell through to the *cross-module* fallback, which reported
//! `Function not found: get` on a purely local type. Generic types were
//! therefore data-only containers: fields worked, methods never did, even at
//! `T = int` and even when the method never mentioned `T`.
//!
//! The metadata was always there — a method declared inside a generic type
//! records `generic_body` and `type_parameters = enclosing ++ own` — only the
//! resolution half was missing.

use p7::compile_and_run;
use p7::interpreter::context::Data;

fn run_ok(src: &str) -> Data {
    compile_and_run(src.to_string(), "main").expect("compile + run")
}

// --- instance methods ----------------------------------------------------

#[test]
fn generic_struct_instance_method_returning_the_type_parameter() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn get(ref self) -> T { self.v }
}

fn main() -> int {
    let w = Wrapper<int>(41);
    w.get() + 1
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_method_that_never_mentions_the_type_parameter() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn tag(ref self) -> int { 7 }
}

fn main() -> int {
    let w = Wrapper<string>("hi");
    w.tag()
}
"#;
    assert_eq!(run_ok(src), Data::Int(7));
}

#[test]
fn generic_struct_method_takes_the_type_parameter_as_an_argument() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn replaced(ref self, other: T) -> T { other }
}

fn main() -> int {
    let w = Wrapper<int>(1);
    w.replaced(42)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn two_instantiations_get_independent_methods() {
    // The monomorphization cache keys on (base func id, type args); distinct
    // instantiations must not share a compiled body.
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn get(ref self) -> T { self.v }
}

fn main() -> int {
    let a = Wrapper<int>(40);
    let b = Wrapper<string>("xx");
    a.get() + b.get().len_bytes()
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_method_mutates_through_refmut_self() {
    let src = r#"
struct Counter<T>(pub v: T, pub hits: int) {
    pub fn bump(refmut self) { self.hits = self.hits + 1; }
}

fn main() -> int {
    let mut c = Counter<int>(0, 0);
    c.bump();
    c.bump();
    c.hits
}
"#;
    assert_eq!(run_ok(src), Data::Int(2));
}

#[test]
fn generic_struct_method_called_through_a_box_receiver() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn get(ref self) -> T { self.v }
}

fn main() -> int {
    let w = box(Wrapper<int>(42));
    w.get()
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_method_calls_a_sibling_method() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn get(ref self) -> T { self.v }
    pub fn doubled(ref self) -> int { self.get() + self.get() }
}

fn main() -> int {
    let w = Wrapper<int>(21);
    w.doubled()
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_enum_instance_method() {
    let src = r#"
enum Opt<T>(
    Nothing: int,
    Just: T,
) {
    pub fn tag(ref self) -> int { 42 }
}

fn main() -> int {
    let o = Opt<int>.Just(5);
    o.tag()
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

// --- methods carrying their own type parameters --------------------------

#[test]
fn generic_struct_method_with_its_own_type_parameter_turbofished() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn pick<U>(ref self, u: U) -> U { u }
}

fn main() -> int {
    let w = Wrapper<string>("x");
    w.pick<int>(42)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_method_with_its_own_type_parameter_inferred() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn pick<U>(ref self, u: U) -> U { u }
}

fn main() -> int {
    let w = Wrapper<string>("x");
    w.pick(42)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_method_mixes_struct_and_method_type_parameters() {
    // `type_parameters` is stored as `enclosing ++ own`, so the call site has
    // to concatenate the struct's args with the method's in that order.
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn combine<U>(ref self, u: U) -> T { self.v }
}

fn main() -> int {
    let w = Wrapper<int>(42);
    w.combine<string>("ignored")
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

// --- static / associated methods -----------------------------------------

#[test]
fn generic_struct_static_method() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn make(x: T) -> Wrapper<T> { Wrapper<T>(x) }
}

fn main() -> int {
    let w = Wrapper<int>.make(42);
    w.v
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

// --- proto conformance ---------------------------------------------------

#[test]
fn generic_struct_may_declare_proto_conformance() {
    // Conformance cannot be checked at declaration: the method signatures are
    // `unit` placeholders until the type is instantiated. It is checked at
    // monomorphization instead.
    let src = r#"
proto Get { fn get_it(ref self) -> int; }

pub struct[Get] Wrapper<T>(pub v: T) {
    pub fn get_it(ref self) -> int { 42 }
}

fn main() -> int {
    let w: box<Get> = box(Wrapper<int>(1));
    w.get_it()
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_failing_conformance_is_rejected_at_instantiation() {
    let src = r#"
proto Get { fn get_it(ref self) -> int; }

pub struct[Get] Wrapper<T>(pub v: T) {
    pub fn get_it(ref self) -> string { "wrong" }
}

fn main() -> int {
    let w = Wrapper<int>(1);
    0
}
"#;
    let err = compile_and_run(src.to_string(), "main")
        .expect_err("a conformance violation must still be an error");
    let msg = format!("{:?}", err);
    assert!(
        msg.contains("get_it"),
        "expected a conformance diagnostic naming the method, got: {}",
        msg
    );
}

// --- type parameters in body type position -------------------------------

#[test]
fn type_parameter_is_usable_in_type_position_inside_a_generic_body() {
    // Monomorphized bodies are the *generic* AST; nothing substitutes types
    // inside them, so a type parameter named in the body has to be bound to
    // its concrete type while that body is generated. Without this a static
    // factory like `fn make(x: T) -> Wrapper<T> { Wrapper<T>(x) }` cannot be
    // written at all.
    let src = r#"
fn wrap<T>(v: T) -> T {
    let x: T = v;
    x
}

fn main() -> int {
    wrap<int>(42)
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}

#[test]
fn generic_struct_method_names_its_own_type_parameter_in_the_body() {
    let src = r#"
struct Wrapper<T>(pub v: T) {
    pub fn copy_of(ref self) -> Wrapper<T> {
        let again: T = self.v;
        Wrapper<T>(again)
    }
}

fn main() -> int {
    let w = Wrapper<int>(42);
    w.copy_of().v
}
"#;
    assert_eq!(run_ok(src), Data::Int(42));
}
