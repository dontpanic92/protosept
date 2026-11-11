use p7::embedding::{CallOutcome, Runtime};
use p7::interpreter::context::{Context, Data, Struct};
use p7::interpreter::native::{NativeSignature, NativeType};
use std::cell::Cell;
use std::rc::Rc;

#[test]
fn callback_results_remain_roots_until_host_invocation_returns() {
    let module = p7::compile(
        r#"
@intrinsic(name="host.twice")
fn twice(callback: fn() -> box<int>) -> int;
@intrinsic(name="host.gc")
fn gc() -> int;
fn run() -> int {
    twice(() => { gc(); box(42) })
}
"#
        .into(),
    )
    .unwrap();
    let mut runtime = Runtime::new();
    runtime.register_native_function(
        "host.gc",
        NativeSignature::new(Vec::new(), Some(NativeType::Int)),
        |context, _| {
            context.collect_garbage()?;
            Ok(Some(Data::Int(0)))
        },
    );
    runtime.register_native_function(
        "host.twice",
        NativeSignature::new(vec![NativeType::Closure], Some(NativeType::Int)),
        |context, args| {
            let first = context.call_closure(&args[0], Vec::new())?;
            context.call_closure(&args[0], Vec::new())?;
            let Data::BoxRef { idx, generation } = first else {
                panic!("expected boxed callback result");
            };
            Ok(Some(context.box_heap.get(idx, generation)?.clone()))
        },
    );
    runtime.load_module(module);
    assert!(matches!(
        runtime.call("run", Vec::new()).unwrap(),
        CallOutcome::Returned(Some(Data::Int(42)))
    ));
    runtime.context_mut().collect_garbage().unwrap();
    assert_eq!(runtime.context().box_heap.live_count(), 0);
}

#[test]
fn array_map_keeps_earlier_struct_results_alive_during_later_callbacks() {
    let module = p7::compile(
        r#"
struct Holder(pub value: box<int>);
@intrinsic(name="host.gc")
fn gc() -> int;
fn run() -> int {
    let values = [Holder(box(1)), Holder(box(2))];
    let mapped = values.map((value: Holder) => { gc(); Holder(box(42)) });
    *mapped[0].value
}
"#
        .into(),
    )
    .unwrap();
    let mut runtime = Runtime::new();
    runtime.register_native_function(
        "host.gc",
        NativeSignature::new(Vec::new(), Some(NativeType::Int)),
        |context, _| {
            context.collect_garbage()?;
            Ok(Some(Data::Int(0)))
        },
    );
    runtime.load_module(module);
    assert!(matches!(
        runtime.call("run", Vec::new()).unwrap(),
        CallOutcome::Returned(Some(Data::Int(42)))
    ));
}

#[test]
fn foreign_owner_in_reachable_struct_finalizes_only_after_last_root_is_gone() {
    let mut context = Context::new();
    let finalized = Rc::new(Cell::new(0));
    let calls = finalized.clone();
    context.register_host_function("release".into(), move |context| {
        let frame = context.stack_frame_mut()?;
        assert_eq!(frame.stack.pop(), Some(Data::string("test.Owner")));
        assert_eq!(frame.stack.pop(), Some(Data::Int(42)));
        calls.set(calls.get() + 1);
        Ok(())
    });
    context.register_foreign_type("test.Owner", Some("release"));
    let (idx, generation) = context.box_heap.alloc(Data::Foreign {
        type_tag: "test.Owner".into(),
        handle: 42,
        owned: true,
        handle_generation: None,
    });
    context.heap.push(Struct {
        fields: vec![Data::BoxRef { idx, generation }],
    });
    let root = context.add_external_root(Data::StructRef(0));
    context.collect_garbage().unwrap();
    assert_eq!(finalized.get(), 0);
    context.remove_external_root(root);
    context.collect_garbage().unwrap();
    context.collect_garbage().unwrap();
    assert_eq!(finalized.get(), 1);
}
