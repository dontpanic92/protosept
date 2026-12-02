//! Regression coverage for the builtin `Ord` proto and the generic
//! `min` / `max` / `clamp` intrinsics.
//!
//! Before this change `min`/`max`/`clamp` were declared `int`-only, which is
//! why the UI scripts spelled float minimum out by hand
//! (`if sx < sy { sx } else { sy }` appeared 9x across the `.p7` sources).
//! They are now `fn min<T: Ord>(a: T, b: T) -> T`, with `Ord` satisfied
//! implicitly by the orderable primitives (`int`, `float`, `string`).
//!
//! These are also the first *generic intrinsic* functions in the language:
//! signature-only declarations carrying both `@intrinsic(...)` and type
//! parameters. Monomorphization has to substitute the signature without
//! demanding a body, and codegen must still lower the call to `InvokeHost`.

use p7::compile_and_run;
use p7::interpreter::context::Data;

fn run_ok(src: &str) -> Data {
    compile_and_run(src.to_string(), "main").expect("compile + run")
}

#[test]
fn tiny_pure_function_is_inlined_at_call_site() {
    let module = p7::compile(
        r#"
fn scale(x: int) -> int { return x * 2; }
fn main() -> int { scale(21) }
"#
        .to_string(),
    )
    .expect("compile");
    let instructions = p7::bytecode::disassemble(&module.instructions);
    assert!(!instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::Call(symbol)
            if module
                .symbols
                .get(*symbol as usize)
                .is_some_and(|symbol| symbol.name == "scale")
    )));
    let mut context = p7::interpreter::context::Context::new();
    context.load_module(module);
    context.push_function("main", vec![]);
    context.resume().expect("run");
    assert_eq!(context.stack[0].stack.pop(), Some(Data::Int(42)));
}

#[test]
fn recursive_function_is_not_inlined() {
    let module = p7::compile(
        r#"
fn recurse(n: int) -> int {
    return if n == 0 { 0 } else { recurse(n - 1) };
}
fn main() -> int { recurse(3) }
"#
        .to_string(),
    )
    .expect("compile");
    let instructions = p7::bytecode::disassemble(&module.instructions);
    assert!(instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::Call(symbol)
            if module
                .symbols
                .get(*symbol as usize)
                .is_some_and(|symbol| symbol.name == "recurse")
    )));
}

fn run_err(src: &str) -> String {
    match compile_and_run(src.to_string(), "main") {
        Ok(v) => panic!("expected failure, got {:?}", v),
        Err(e) => format!("{:?}", e),
    }
}

// --- int (the pre-existing behaviour, now via the generic path) ----------

#[test]
fn min_int() {
    assert_eq!(run_ok("fn main() -> int { min<int>(3, 7) }"), Data::Int(3));
}

#[test]
fn max_int() {
    assert_eq!(run_ok("fn main() -> int { max<int>(3, 7) }"), Data::Int(7));
}

#[test]
fn clamp_int() {
    assert_eq!(
        run_ok("fn main() -> int { clamp<int>(42, 0, 10) }"),
        Data::Int(10)
    );
    assert_eq!(
        run_ok("fn main() -> int { clamp<int>(-42, 0, 10) }"),
        Data::Int(0)
    );
    assert_eq!(
        run_ok("fn main() -> int { clamp<int>(5, 0, 10) }"),
        Data::Int(5)
    );
}

// --- float (the motivating case) ----------------------------------------

#[test]
fn min_float() {
    assert_eq!(
        run_ok("fn main() -> float { min<float>(1.5, 0.25) }"),
        Data::Float(0.25)
    );
}

#[test]
fn max_float() {
    assert_eq!(
        run_ok("fn main() -> float { max<float>(1.5, 0.25) }"),
        Data::Float(1.5)
    );
}

#[test]
fn clamp_float() {
    assert_eq!(
        run_ok("fn main() -> float { clamp<float>(2.5, 0.0, 1.0) }"),
        Data::Float(1.0)
    );
}

/// The exact pattern this change exists to delete: letterbox fit scale.
#[test]
fn float_min_replaces_letterbox_conditional() {
    let src = r#"
        fn fit_scale(avail_w: float, avail_h: float, native_w: float, native_h: float) -> float {
            min<float>(avail_w / native_w, avail_h / native_h)
        }
        fn main() -> float { fit_scale(1600.0, 600.0, 800.0, 600.0) }
    "#;
    // 1600/800 = 2.0, 600/600 = 1.0 -> height is the binding constraint.
    assert_eq!(run_ok(src), Data::Float(1.0));
}

// --- string --------------------------------------------------------------

#[test]
fn min_max_string() {
    assert_eq!(
        run_ok("fn main() -> string { min<string>(\"pear\", \"apple\") }"),
        Data::string("apple")
    );
    assert_eq!(
        run_ok("fn main() -> string { max<string>(\"pear\", \"apple\") }"),
        Data::string("pear")
    );
}

// --- bound enforcement ---------------------------------------------------

/// `bool` is deliberately excluded from `Ord` — ordering booleans is not
/// meaningful for `min`/`max`/`clamp`, so the bound must reject it.
#[test]
fn bool_does_not_satisfy_ord() {
    let err = run_err("fn main() -> bool { min<bool>(true, false) }");
    assert!(
        err.contains("Ord"),
        "expected an Ord bound violation, got: {err}"
    );
}

/// A user struct with no declared conformance must not satisfy `Ord`.
#[test]
fn plain_struct_does_not_satisfy_ord() {
    let src = r#"
        struct P(x: int);
        fn main() -> int { let p = min<P>(P(1), P(2)); p.x }
    "#;
    let err = run_err(src);
    assert!(
        err.contains("Ord"),
        "expected an Ord bound violation, got: {err}"
    );
}

// --- runtime guards ------------------------------------------------------

#[test]
fn clamp_rejects_inverted_bounds() {
    let err = run_err("fn main() -> int { clamp<int>(5, 10, 0) }");
    assert!(
        err.contains("clamp"),
        "expected a clamp bounds error, got: {err}"
    );
}

// --- generic intrinsics are usable from a generic caller -----------------

/// Exercises the monomorphization path twice for the same intrinsic with
/// different type arguments, ensuring the per-instantiation cache does not
/// collapse `min<int>` and `min<float>` onto one signature.
#[test]
fn two_instantiations_coexist() {
    let src = r#"
        fn main() -> float {
            let i = min<int>(4, 9);
            let f = min<float>(4.0, 9.0);
            (i as float) + f
        }
    "#;
    assert_eq!(run_ok(src), Data::Float(8.0));
}

/// Regression for a **pre-existing** monomorphization bug surfaced by the
/// above: `push_symbol` registers a symbol in the enclosing scope's `children`
/// map keyed by name, and that entry survives the matching `pop_symbol`.
/// Monomorphized functions were registered under their *base* name, so the
/// first instantiation permanently overwrote the generic declaration and a
/// second instantiation at a different type in the same scope failed with
/// "0 type parameters / 1 type arguments".
///
/// This affected ordinary user generics too, not just the intrinsic ones —
/// hence the plain `identity<T>` coverage here.
#[test]
fn user_generic_two_instantiations_in_one_scope() {
    let src = r#"
        fn identity<T>(x: T) -> T { x }
        fn main() -> float {
            let a = identity<int>(4);
            let b = identity<float>(2.0);
            (a as float) + b
        }
    "#;
    assert_eq!(run_ok(src), Data::Float(6.0));
}

// --- inference: generic calls without explicit type arguments ------------
//
// `min`/`max`/`clamp` were `int`-only *non-generic* functions before this
// change, so `min(3, 7)` had to keep working. Codegen now infers the type
// arguments of a generic call whose parameters are all bare type-parameter
// names, which both preserves that source compatibility and makes the float
// form read naturally (`min(sx, sy)`).

#[test]
fn inferred_min_max_clamp_int() {
    assert_eq!(run_ok("fn main() -> int { min(3, 7) }"), Data::Int(3));
    assert_eq!(run_ok("fn main() -> int { max(3, 7) }"), Data::Int(7));
    assert_eq!(
        run_ok("fn main() -> int { clamp(15, 0, 10) }"),
        Data::Int(10)
    );
}

#[test]
fn inferred_min_max_clamp_float() {
    assert_eq!(
        run_ok("fn main() -> float { min(1.5, 0.25) }"),
        Data::Float(0.25)
    );
    assert_eq!(
        run_ok("fn main() -> float { max(1.5, 0.25) }"),
        Data::Float(1.5)
    );
    assert_eq!(
        run_ok("fn main() -> float { clamp(1.5, 0.0, 1.0) }"),
        Data::Float(1.0)
    );
}

#[test]
fn inferred_min_string() {
    assert_eq!(
        run_ok("fn main() -> string { max(\"a\", \"b\") }"),
        Data::string("b")
    );
}

/// Inference also covers ordinary user generics, not just the builtins.
#[test]
fn inferred_user_generic() {
    let src = r#"
        fn identity<T>(x: T) -> T { x }
        fn main() -> float { identity(1.5) }
    "#;
    assert_eq!(run_ok(src), Data::Float(1.5));
}

#[test]
fn inferred_two_instantiations_in_one_scope() {
    let src = r#"
        fn main() -> float {
            let a = min(4, 9);
            let b = min(4.0, 9.0);
            (a as float) + b
        }
    "#;
    assert_eq!(run_ok(src), Data::Float(8.0));
}

/// Conflicting bindings for one type parameter must be a clear error, not a
/// silent coercion.
#[test]
fn inference_rejects_conflicting_arguments() {
    let err = run_err("fn main() -> float { min(1, 2.0) }");
    assert!(
        err.contains("already inferred"),
        "expected a conflicting-inference error, got: {err}"
    );
}

/// Bounds are still enforced on the inferred type argument.
#[test]
fn inference_still_enforces_ord_bound() {
    let err = run_err("fn main() -> bool { min(true, false) }");
    assert!(
        err.contains("Ord"),
        "expected an Ord bound violation, got: {err}"
    );
}

/// Structural signatures (`array<T>` rather than a bare `T`) are outside the
/// narrow inference rule and must report an actionable message.
#[test]
fn structural_generic_requires_explicit_type_args() {
    let src = r#"
        fn first<T>(xs: array<T>) -> T { xs[0] }
        fn main() -> int { let xs: array<int> = [1, 2]; first(xs) }
    "#;
    let err = run_err(src);
    assert!(
        err.contains("explicit"),
        "expected a turbofish hint, got: {err}"
    );
}
