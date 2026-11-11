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
    let mut copied = r;
    copied.w = 99.0;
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

#[test]
fn copy_bindings_fields_and_boxes_have_independent_value_storage() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        struct Holder(pub point: Point);
        fn main() -> int {
            let mut original = Point(1);
            let mut copied = original;
            let holder = Holder(original);
            let boxed = box(original);
            copied.x = 2;
            boxed.x = 3;
            original.x = 4;
            copied = original;
            original.x = 5;
            original.x * 1000 + copied.x * 100 + holder.point.x * 10 + boxed.x
        }
        "#
        ),
        Data::Int(5413)
    );
}

#[test]
fn copy_array_elements_and_closure_captures_are_independent() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        fn main() -> int {
            let mut original = Point(1);
            let mut values = [original, original];
            let captured = () => original.x;
            original.x = 9;
            values[0].x = 7;
            values[0].x * 100 + values[1].x * 10 + captured()
        }
        "#
        ),
        Data::Int(711)
    );
}

#[test]
fn copy_tuples_preserve_borrowed_aliases_but_isolate_value_members() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        fn main() -> int {
            let mut original = Point(1);
            let tuple = (ref(original), original);
            let mut copied = tuple;
            original.x = 8;
            (copied.1).x = 7;
            (copied.0).x * 100 + (tuple.1).x * 10 + (copied.1).x
        }
        "#
        ),
        Data::Int(817)
    );
}

#[test]
fn copying_aggregate_collections_isolates_nested_values_and_shares_boxes() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        struct[Copy] Group(
            pub values: array<Point>,
            pub lookup: HashMap<int, Point>,
            pub shared: box<Point>
        );
        fn main() -> int {
            let original = Group([Point(1)], {1: Point(2)}, box(Point(3)));
            let mut copied = original;
            copied.values[0].x = 7;
            copied.lookup[1].x = 8;
            copied.shared.x = 9;
            original.values[0].x * 100 + original.lookup[1].x * 10 + original.shared.x
        }
        "#
        ),
        Data::Int(129)
    );
}

#[test]
fn copying_aggregate_values_preserves_array_search_equality() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        fn main() -> int {
            let point = Point(3);
            let values = [point, Point(4)];
            values.index_of(point) * 100
                + values.index_of(Point(4)) * 10
                + values.index_of(Point(5))
        }
        "#
        ),
        Data::Int(9)
    );
}

#[test]
fn copied_nullable_results_do_not_alias_a_borrowed_source() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        fn snapshot(value: ref<Point>) -> ?Point { *value }
        fn main() -> int {
            let mut original = Point(1);
            let first = snapshot(ref(original));
            let second = first;
            let missing: ?Point = null;
            let copied_missing = missing;
            original.x = 9;
            if copied_missing == null { first!.x * 10 + second!.x } else { 0 }
        }
        "#
        ),
        Data::Int(11)
    );
}

#[test]
fn copying_collection_operations_isolates_nested_struct_elements() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        fn main() -> int {
            let source = [Point(1), Point(2)];
            let mut sliced = source.slice(0, 2);
            let mut filtered = source.filter((p: Point) => p.x == 1);
            let lookup = {1: Point(3)};
            let mut values = lookup.values();
            sliced[0].x = 7;
            filtered[0].x = 8;
            values[0].x = 9;
            source[0].x * 100 + source[1].x * 10 + lookup[1].x
        }
        "#
        ),
        Data::Int(123)
    );
}

#[test]
fn copied_destructured_values_do_not_alias_their_source() {
    assert_eq!(
        run_ok(
            r#"
        struct[Copy] Point(pub x: int);
        struct[Copy] Holder(pub point: Point);
        enum[Copy] Choice(Item: Point);
        fn main() -> int {
            let tuple = (Point(1), 0);
            let mut (from_tuple, _) = tuple;
            from_tuple.x = 7;
            let holder = Holder(Point(2));
            let mut Holder(from_struct) = holder;
            from_struct.x = 8;
            let choice = Choice.Item(Point(3));
            let mut Choice.Item(from_enum) = choice;
            from_enum.x = 9;
            let remaining = match choice { Choice.Item(point) => point.x };
            (tuple.0).x * 100 + holder.point.x * 10 + remaining
        }
        "#
        ),
        Data::Int(123)
    );
}
