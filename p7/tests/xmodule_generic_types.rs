//! Cross-module generic *types* (`specs/language-gaps.md` #29).
//!
//! Generic *functions* have crossed module boundaries since #28, but generic
//! types could not even be constructed: `lib.Wrapper<int>(41)` parses as a
//! qualified turbofish, which was always read as a generic *function* request
//! and reported the misleading `Function not found: Wrapper<int>`.
//!
//! Methods need more than a construction fix. A generic type's method bodies
//! and field-default expressions name the *defining* module's symbols — the
//! same constraint behind #25/#28 — so the importer cannot monomorphize an
//! imported generic locally. It requests the instantiation from the defining
//! module (`xgeneric::GenericTypeRequest`), which materializes the type, all of
//! its methods and its default thunks, and then imports the concrete result.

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

const TYPELIB: &str = r#"
pub let BASE: int = 100;

pub struct Wrapper<T>(pub v: T, pub n: int = BASE) {
    pub fn get(ref self) -> T { self.v }
    pub fn bumped(ref self) -> int { self.n + 1 }
    pub fn make(x: T) -> Wrapper<T> { Wrapper<T>(x) }
}
"#;

#[test]
fn xmod_generic_type_can_be_constructed() {
    let user = r#"
import typelib;
pub fn entry() -> int {
    let w = typelib.Wrapper<int>(41);
    w.v + 1
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_type_instance_method() {
    let user = r#"
import typelib;
pub fn entry() -> int {
    let w = typelib.Wrapper<int>(41);
    w.get() + 1
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_type_field_default_is_evaluated_in_its_own_module() {
    // The default names `BASE`, which exists only in `typelib`. Monomorphizing
    // in the importer would compile the thunk there and fail with
    // `Variable not found: BASE`.
    let user = r#"
import typelib;
pub fn entry() -> int {
    let w = typelib.Wrapper<int>(1);
    w.n
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(100));
}

#[test]
fn xmod_generic_type_method_reads_a_defaulted_field() {
    let user = r#"
import typelib;
pub fn entry() -> int {
    let w = typelib.Wrapper<int>(1);
    w.bumped()
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(101));
}

#[test]
fn xmod_generic_type_in_a_signature_and_field_access() {
    let user = r#"
import typelib;

fn take(w: typelib.Wrapper<int>) -> int { w.v }

pub fn entry() -> int {
    take(typelib.Wrapper<int>(42))
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_type_two_instantiations_stay_distinct() {
    let user = r#"
import typelib;
pub fn entry() -> int {
    let a = typelib.Wrapper<int>(40);
    let b = typelib.Wrapper<string>("xx");
    a.get() + b.get().len_bytes()
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_type_static_method() {
    let user = r#"
import typelib;
pub fn entry() -> int {
    let w = typelib.Wrapper<int>.make(42);
    w.v
}
"#;
    assert_eq!(run_entry(user, &[("typelib", TYPELIB)]), Data::Int(42));
}

const PROTOLIB: &str = r#"
pub proto Get { fn get_it(ref self) -> int; }

pub struct[Get] Holder<T>(pub v: T, pub bonus: int) {
    pub fn get_it(ref self) -> int { self.bonus }
}
"#;

#[test]
fn xmod_generic_type_dispatches_through_a_proto_box() {
    // Conformance is checked at instantiation (#30) inside the defining module,
    // and the vtable is built from the instantiated type's method children —
    // both have to happen in `protolib` for this dispatch to resolve.
    let user = r#"
import protolib;
pub fn entry() -> int {
    let g: box<protolib.Get> = box(protolib.Holder<int>(1, 42));
    g.get_it()
}
"#;
    assert_eq!(run_entry(user, &[("protolib", PROTOLIB)]), Data::Int(42));
}

#[test]
fn xmod_generic_type_used_by_a_third_module() {
    // `mid` imports and instantiates `typelib.Wrapper<int>`; the entry module
    // only talks to `mid`. The instantiation must be materialized in `typelib`
    // once and reused, not duplicated per importer.
    let mid = r#"
import typelib;
pub fn wrapped(n: int) -> int {
    let w = typelib.Wrapper<int>(n);
    w.get()
}
"#;
    let user = r#"
import mid;
import typelib;
pub fn entry() -> int {
    let direct = typelib.Wrapper<int>(2);
    mid.wrapped(40) + direct.get()
}
"#;
    assert_eq!(
        run_entry(user, &[("typelib", TYPELIB), ("mid", mid)]),
        Data::Int(42)
    );
}
