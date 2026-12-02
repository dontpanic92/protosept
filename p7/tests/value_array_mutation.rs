//! Regression tests: value (non-boxed) `array<T>` mutation gated on `let mut`,
//! mirroring Swift's `var` arrays. No `box<array<T>>` is required for a local
//! mutable array; mutation through an immutable `let` is rejected.

use p7::{compile, compile_and_run, interpreter::context::Data};

fn run(source: &str) -> Data {
    compile_and_run(source.to_string(), "entry").expect("compile_and_run")
}

fn expect_compile_err(source: &str, needle: &str) {
    let err = compile(source.to_string()).expect_err("expected compile error");
    let msg = format!("{}", err);
    assert!(
        msg.contains(needle),
        "expected error containing {needle:?}, got: {msg}"
    );
}

#[test]
fn let_mut_value_array_element_assign() {
    let result = run(r#"
pub fn entry() -> int {
    let mut xs = [1, 2, 3];
    xs[0] = 9;
    xs[2] = xs[0];
    xs[0] + xs[1] + xs[2]
}
"#);
    assert!(matches!(result, Data::Int(20)), "got {:?}", result);
}

#[test]
fn let_value_array_element_assign_rejected() {
    expect_compile_err(
        r#"
pub fn entry() -> int { let xs = [1,2,3]; xs[0] = 9; xs[0] }
"#,
        "not a mutable place",
    );
}

#[test]
fn let_mut_value_array_push_and_len() {
    let source = r#"
pub fn entry() -> int {
    let mut xs = [1, 2, 3];
    xs.push(4);
    xs.push(5);
    xs.len()
}
"#;
    let result = run(source);
    assert!(matches!(result, Data::Int(5)), "got {:?}", result);
    let module = compile(source.to_string()).expect("compile");
    let instructions = p7::bytecode::disassemble(&module.instructions);
    assert!(instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::CallIntrinsic(id)
            if *id == p7::bytecode::IntrinsicId::ArrayPushValue as u32
    )));
    assert!(instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::CallIntrinsic(id)
            if *id == p7::bytecode::IntrinsicId::ArrayLen as u32
    )));
}

#[test]
fn let_mut_value_array_pop() {
    let result = run(r#"
pub fn entry() -> int {
    let mut xs = [10, 20, 30];
    let p = xs.pop();
    p! + xs.len()
}
"#);
    assert!(matches!(result, Data::Int(32)), "got {:?}", result);
}

#[test]
fn let_mut_value_array_insert_remove() {
    let result = run(r#"
pub fn entry() -> int {
    let mut xs = [1, 2, 3];
    xs.insert(1, 99);
    let r = xs.remove(0);
    r! + xs[0] + xs[1] + xs[2]
}
"#);
    // r=1, xs=[99,2,3] -> 1+99+2+3 = 105
    assert!(matches!(result, Data::Int(105)), "got {:?}", result);
}

#[test]
fn let_value_array_push_rejected() {
    expect_compile_err(
        r#"
pub fn entry() -> int { let xs = [1,2,3]; xs.push(4); xs.len() }
"#,
        "not a mutable place",
    );
}

#[test]
fn boxed_array_push_compiles_as_trusted_intrinsic() {
    let source = r#"
pub fn entry() -> int {
    let xs = box([1, 2, 3]);
    xs.push(4);
    xs.len()
}
"#;
    assert_eq!(run(source), Data::Int(4));
    let module = compile(source.to_string()).expect("compile");
    let instructions = p7::bytecode::disassemble(&module.instructions);
    assert!(instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::CallIntrinsic(id)
            if *id == p7::bytecode::IntrinsicId::ArrayPush as u32
    )));
    assert!(!instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::InvokeHost(index)
            if module.string_constants[*index as usize] == "array.push"
    )));
}

#[test]
fn boxed_array_alias_observes_mutation() {
    let result = run(r#"
pub fn entry() -> int {
    let xs = box([1, 2, 3]);
    let alias = xs;
    xs.push(4);
    alias.len()
}
"#);
    assert_eq!(result, Data::Int(4));
}

#[test]
fn boxed_array_extend_literal_is_one_bulk_intrinsic() {
    let source = r#"
pub fn entry() -> int {
    let xs = box([1, 2]);
    xs.extend([3, 4, 5]);
    xs.len() * 10 + xs[4]
}
"#;
    assert_eq!(run(source), Data::Int(55));
    let module = compile(source.to_string()).expect("compile");
    let instructions = p7::bytecode::disassemble(&module.instructions);
    assert!(instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::CallIntrinsicN(id, 3)
            if *id == p7::bytecode::IntrinsicId::ArrayExtendLiteral as u32
    )));
    assert_eq!(
        instructions
            .iter()
            .filter(|instruction| matches!(
                instruction,
                p7::bytecode::Instruction::CallIntrinsic(id)
                    if *id == p7::bytecode::IntrinsicId::ArrayNew as u32
            ))
            .count(),
        1,
        "only the initial destination should be materialized"
    );
}

#[test]
fn value_array_extend_uses_bulk_storeback() {
    let source = r#"
pub fn entry() -> int {
    let mut xs = [1];
    xs.extend([2, 3, 4]);
    xs[1] + xs[2] + xs[3]
}
"#;
    assert_eq!(run(source), Data::Int(9));
    let module = compile(source.to_string()).expect("compile");
    let instructions = p7::bytecode::disassemble(&module.instructions);
    assert!(instructions.iter().any(|instruction| matches!(
        instruction,
        p7::bytecode::Instruction::CallIntrinsicN(id, 3)
            if *id == p7::bytecode::IntrinsicId::ArrayExtendLiteralValue as u32
    )));
}

#[test]
fn boxed_array_mutation_still_works() {
    let result = run(r#"
pub fn entry() -> int {
    let xs = box([1, 2, 3]);
    xs.push(4);
    xs[0] = 9;
    xs[0] + xs.len()
}
"#);
    assert!(matches!(result, Data::Int(13)), "got {:?}", result);
}

#[test]
fn value_array_read_methods_work() {
    let result = run(r#"
pub fn entry() -> int {
    let xs = [5, 6, 7];
    xs.len() + xs[1]
}
"#);
    assert!(matches!(result, Data::Int(9)), "got {:?}", result);
}
