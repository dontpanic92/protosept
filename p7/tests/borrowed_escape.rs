use p7::compile;
use p7::{compile_and_run, interpreter::context::Data};

fn rejects(source: &str) {
    let error = compile(source.into()).expect_err("borrowed view must not escape");
    let message = error.to_string();
    assert!(
        message.contains("non-escapable") || message.contains("borrowed view"),
        "expected borrowed-view diagnostic, got {message}"
    );
}

#[test]
fn nested_views_cannot_be_boxed_or_put_in_collections() {
    for source in [
        "fn main() { let x = 1; let b = box(ref(x)); }",
        "fn main() { let x = 1; let b = box((ref(x), 0)); }",
        "fn main() { let x = 1; let values = [(ref(x), 0)]; }",
        r#"fn main() { let x = 1; let values = {"x": (ref(x), 0)}; }"#,
        "fn accept(value: box<?ref<int>>) {}",
        "fn main() { let values: HashMap<string, ?refmut<int>> = HashMap<string, ?refmut<int>>(); }",
    ] {
        rejects(source);
    }
}

#[test]
fn returned_views_are_checked_recursively_and_after_generic_substitution() {
    for source in [
        "fn escape(x: ref<int>) -> (ref<int>, int) { (x, 0) }",
        "fn escape(x: ref<int>) -> ?ref<int> { x }",
        "fn identity<T>(value: T) -> T { value } fn main() { let x = 1; identity<ref<int>>(ref(x)); }",
        "struct Wrapper<T>(value: T); fn main() { let x = 1; Wrapper<(ref<int>, int)>((ref(x), 0)); }",
    ] {
        rejects(source);
    }
}

#[test]
fn closures_cannot_capture_nested_views_or_return_new_ones() {
    for source in [
        "fn main() { let x = 1; let r = (ref(x), 0); let f = () => r.0; }",
        "fn main() { let mut x = 1; let r = refmut(x); let f = () => *r; }",
        "fn main() { let f = () => { let x = 1; ref(x) }; }",
    ] {
        rejects(source);
    }
}

#[test]
fn returned_callable_can_accept_a_scoped_view_without_capturing_one() {
    let result = compile_and_run(
        r#"
fn make_reader() -> fn(ref<int>) -> int {
    (value: ref<int>) => *value
}
fn main() -> int {
    let reader = make_reader();
    let value = 42;
    reader(ref(value))
}
"#
        .into(),
        "main",
    )
    .expect("callable signature does not store a view");
    assert_eq!(result, Data::Int(42));
}
