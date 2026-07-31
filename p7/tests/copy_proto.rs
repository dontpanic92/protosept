//! Regression coverage for the builtin `Copy` marker proto.
//!
//! `Type::is_copy_treated` (semantic.rs) has always looked for a conformance
//! named `Copy` on structs and enums, and the language spec documents `T: Copy`
//! as a bound — but the proto itself was never *declared* anywhere, so
//! `struct[Copy] Rect(...)` failed with `TypeNotFound { name: "Copy" }` and
//! there was no way to opt a value aggregate out of move semantics.
//!
//! This matters for the declarative UI layer: `Rect` / `Size` / `Color` are
//! passed by value through `measure` / `paint` and are routinely used more than
//! once in a single expression (e.g. measuring a child and then painting into
//! the same available rect). Without `Copy` every second use is a
//! `UseAfterMove`.

use p7::interpreter::context::{Context, Data};
use p7::{InMemoryModuleProvider, ModuleProvider, compile_and_run};

fn run_ok(src: &str) -> Data {
    compile_and_run(src.to_string(), "main").expect("compile + run")
}

fn run_err(src: &str) -> String {
    match compile_and_run(src.to_string(), "main") {
        Ok(v) => panic!("expected failure, got {:?}", v),
        Err(e) => format!("{:?}", e),
    }
}

#[test]
fn copy_struct_can_be_passed_by_value_twice() {
    let src = r#"
        struct[Copy] Size(pub w: float, pub h: float);
        fn area(s: Size) -> float { s.w * s.h }
        fn main() -> float { let s = Size(2.0, 3.0); area(s) + area(s) }
    "#;
    assert_eq!(run_ok(src), Data::Float(12.0));
}

#[test]
fn copy_struct_survives_repeated_use_with_field_access() {
    let src = r#"
        struct[Copy] Rect(pub x: float, pub y: float, pub w: float, pub h: float);
        fn width(r: Rect) -> float { r.w }
        fn main() -> float { let r = Rect(0.0, 0.0, 2.0, 3.0); width(r) + width(r) + r.h }
    "#;
    assert_eq!(run_ok(src), Data::Float(7.0));
}

#[test]
fn copy_struct_methods_compose() {
    let src = r#"
        struct[Copy] Rect(pub x: float, pub y: float, pub w: float, pub h: float) {
            pub fn right(ref self) -> float { self.x + self.w }
            pub fn inset(ref self, d: float) -> Self {
                Rect(self.x + d, self.y + d, self.w - d - d, self.h - d - d)
            }
        }
        fn main() -> float {
            let r = Rect(0.0, 0.0, 10.0, 10.0);
            r.inset(1.0).right() + r.right()
        }
    "#;
    assert_eq!(run_ok(src), Data::Float(19.0));
}

/// The default must stay move-by-value — `Copy` is strictly opt-in.
#[test]
fn non_copy_struct_still_moves() {
    let src = r#"
        struct Size(pub w: float, pub h: float);
        fn area(s: Size) -> float { s.w * s.h }
        fn main() -> float { let s = Size(2.0, 3.0); area(s) + area(s) }
    "#;
    let err = run_err(src);
    assert!(
        err.contains("UseAfterMove"),
        "expected a move error, got: {err}"
    );
}

/// `Copy` conformance must survive import, since the UI geometry types live in
/// `radiance_scripting.ui` and are consumed from every game script module.
#[test]
fn copy_conformance_survives_module_import() {
    let mut provider = InMemoryModuleProvider::new();
    provider.add_module(
        "pkg.gui".to_string(),
        r#"
pub struct[Copy] Rect(pub x: float, pub y: float, pub w: float, pub h: float) {
    pub fn right(ref self) -> float { self.x + self.w }
}
pub fn area(r: Rect) -> float { r.w * r.h }
"#
        .to_string(),
    );

    let module = p7::compile_module_with_provider(
        r#"
import pkg.gui;
pub fn run() -> float {
    let r = gui.Rect(0.0, 0.0, 2.0, 3.0);
    gui.area(r) + gui.area(r) + r.right()
}
"#
        .to_string(),
        "pkg.main",
        provider.clone_boxed(),
    )
    .expect("compile importer");

    let module = p7::bytecode::Module::from_bytes(&module.to_bytes()).expect("deserialize");
    let mut context = Context::new();
    context.load_module(module);
    context.push_function("run", Vec::new());
    context.resume().expect("run");
    assert_eq!(context.stack[0].stack.pop(), Some(Data::Float(14.0)));
}
