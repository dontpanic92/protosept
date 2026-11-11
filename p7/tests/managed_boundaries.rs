use p7::embedding::{CallOutcome, RootedValue, Runtime};
use p7::interpreter::context::{Data, ProtocolValue};
use p7::interpreter::native::{NativeSignature, NativeType};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn runtime(source: &str) -> Runtime {
    let module = p7::compile(source.into()).expect("compile");
    let module = p7::bytecode::Module::from_bytes(&module.to_bytes()).expect("serialize");
    let mut runtime = Runtime::new();
    runtime.load_module(module);
    runtime
}

fn call(runtime: &mut Runtime, name: &str, args: Vec<Data>) -> Option<Data> {
    match runtime.call(name, args).expect("call") {
        CallOutcome::Returned(value) => value,
        outcome => panic!("{outcome:?}"),
    }
}

#[test]
fn host_root_preserves_projected_protocol_identity_and_replacement() {
    let mut runtime = runtime(
        "@foreign(dispatcher=\"value.invoke\", type_tag=\"Value\")
         proto Value { fn read(ref self) -> int; }
         struct[Value] Point(pub x: int) { fn read(ref self) -> int { self.x } }
         struct Owner(pub child: Point);
         @intrinsic(name=\"host.save\")
         fn save(value: &Value, replace: fn(int) -> unit);
         @intrinsic(name=\"host.identity\")
         fn identity(value: &Value) -> &Value;
         fn create() {
             let owner = &Owner(Point(1));
             let field: &Value = &owner.child;
             let same = identity(field);
             save(same, (n: int) => {
                 if n == 2 { owner.child = Point(n); }
                 else { *owner = Owner(Point(n)); }
             });
         }",
    );
    let saved = Rc::new(RefCell::new(None::<(RootedValue, RootedValue)>));
    let native_saved = saved.clone();
    runtime.register_native_function(
        "host.identity",
        NativeSignature::new(
            vec![NativeType::ManagedReference],
            Some(NativeType::ManagedReference),
        ),
        |context, args| {
            context.collect_garbage()?;
            let result = context.retain_reference(&args[0])?;
            assert_eq!(args[0], result);
            Ok(Some(result))
        },
    );
    runtime.register_native_function(
        "host.save",
        NativeSignature::new(
            vec![NativeType::ManagedReference, NativeType::Closure],
            None,
        ),
        move |context, args| {
            *native_saved.borrow_mut() = Some((
                context.root_value(args[0].clone())?,
                context.root_value(args[1].clone())?,
            ));
            Ok(None)
        },
    );
    call(&mut runtime, "create", vec![]);
    let (root, replacement) = saved.borrow_mut().take().unwrap();
    let original = root.get(runtime.context()).unwrap();
    assert!(matches!(original, Data::ManagedReference { .. }));
    assert!(matches!(
        runtime.context().inspect_protocol_value(&original).unwrap(),
        ProtocolValue::Script { foreign_type_tags, .. } if foreign_type_tags == ["Value"]
    ));
    for n in [2, 42] {
        let callback = replacement.get(runtime.context()).unwrap();
        runtime
            .context_mut()
            .call_closure_void(&callback, vec![Data::Int(n)])
            .unwrap();
        runtime.context_mut().collect_garbage().unwrap();
        let value = root.get(runtime.context()).unwrap();
        assert_eq!(value, original);
        assert_eq!(
            runtime
                .context_mut()
                .call_proto_method(value, "read", vec![])
                .unwrap(),
            Some(Data::Int(n))
        );
    }
    drop(replacement);
    runtime.context_mut().collect_garbage().unwrap();
    let value = root.get(runtime.context()).unwrap();
    assert_eq!(
        runtime
            .context_mut()
            .call_proto_method(value, "read", vec![])
            .unwrap(),
        Some(Data::Int(42))
    );
    let clone = root.clone();
    drop(root);
    runtime.context_mut().collect_garbage().unwrap();
    assert!(clone.get(runtime.context()).is_ok());
    drop(clone);
    runtime.context_mut().collect_garbage().unwrap();
    assert_eq!(runtime.context().box_heap.live_count(), 0);
}

#[test]
fn managed_sam_and_legacy_boxes_share_locations_at_api_boundaries() {
    let mut runtime = runtime(
        "proto Action { fn read(ref self) -> int; }
         struct[Action] Point(pub x: int) { fn read(ref self) -> int { self.x } }
         fn invoke(action: &Action) -> int { action.read() }
         fn make() -> &Action { let r = &42; () => *r }
         fn entry() -> int {
             let legacy = box(Point(1));
             let converted: &Action = legacy;
             let cast = legacy as &Action;
             legacy.x = 2;
             let point = &Point(3);
             invoke(converted) + invoke(cast) + invoke(point) + invoke(() => 4) + make().read()
         }",
    );
    assert_eq!(call(&mut runtime, "entry", vec![]), Some(Data::Int(53)));
}

#[test]
fn explicit_box_receiver_contract_is_not_recovered_from_managed_reference() {
    let mut runtime = runtime(
        "proto Owned { fn read(box self) -> int; }
         struct[Owned] Point(pub x: int) { fn read(box self) -> int { self.x } }
         fn make() -> box<Owned> { box(Point(42)) }",
    );
    let legacy = call(&mut runtime, "make", vec![]).unwrap();
    let root = runtime.try_root(legacy.clone()).unwrap();
    assert_eq!(
        runtime
            .context_mut()
            .call_proto_method(legacy.clone(), "read", vec![])
            .unwrap(),
        Some(Data::Int(42))
    );
    let managed = runtime.context().retain_reference(&legacy).unwrap();
    assert!(
        runtime
            .context_mut()
            .call_proto_method(managed, "read", vec![])
            .unwrap_err()
            .to_string()
            .contains("box receiver")
    );
    drop(root);
    runtime.context_mut().collect_garbage().unwrap();
    assert_eq!(runtime.context().box_heap.live_count(), 0);
}

#[test]
fn owned_foreign_results_use_managed_signatures_and_finalize_once() {
    let mut runtime = runtime(
        "@foreign(dispatcher=\"widget.invoke\", type_tag=\"Widget\", finalizer=\"widget.drop\")
         proto Widget {
             fn read(ref self) -> int;
             fn other(ref self) -> &Widget;
             fn accept(ref self, other: &Widget) -> int;
             fn fail(ref self);
         }
         @intrinsic(name=\"widget.make\") fn make() -> &Widget;
         fn create() -> &Widget { make() }
         fn use(value: &Widget) -> int { value.accept(value) }",
    );
    let finalized = Rc::new(RefCell::new(Vec::new()));
    let dropped = finalized.clone();
    runtime
        .context_mut()
        .register_host_function("widget.drop".into(), move |context| {
            let stack = &mut context.stack.last_mut().unwrap().stack;
            assert_eq!(stack.pop(), Some(Data::string("Widget")));
            let value = stack.pop().unwrap();
            dropped.borrow_mut().push(value);
            Ok(())
        });
    runtime.register_native_function(
        "widget.make",
        NativeSignature::new(vec![], Some(NativeType::Foreign)),
        |context, _| Ok(Some(context.alloc_foreign("Widget", 42)?)),
    );
    runtime
        .context_mut()
        .register_host_function("widget.invoke".into(), |context| {
            let stack = &mut context.stack.last_mut().unwrap().stack;
            let tag = stack.pop().unwrap();
            let method = stack.pop().unwrap();
            let slot = stack.pop().unwrap();
            let _result_type = stack.pop().unwrap();
            assert_eq!(tag, Data::string("Widget"));
            let Data::Int(slot) = slot else {
                panic!("slot")
            };
            let count = context.foreign_method_argument_count("Widget", slot as u32)?;
            assert_eq!(
                context.foreign_method_argument_tags("Widget", slot as u32)?,
                if count == 0 {
                    vec![]
                } else {
                    vec![Some("Widget".into())]
                }
            );
            let stack = &mut context.stack.last_mut().unwrap().stack;
            let mut args = Vec::new();
            for _ in 0..count {
                args.push(stack.pop().unwrap());
            }
            let receiver = stack.pop().unwrap();
            let handle = context.foreign_handle(&receiver, "Widget")?;
            context.collect_garbage()?;
            if method == Data::string("fail") {
                return Err(p7::errors::RuntimeError::Other("host failure".into()));
            }
            let result = if method == Data::string("other") {
                context.alloc_foreign("Widget", 7)?
            } else {
                for arg in args {
                    assert_eq!(context.foreign_handle(&arg, "Widget")?, handle);
                }
                Data::Int(handle)
            };
            context.stack.last_mut().unwrap().stack.push(result);
            Ok(())
        });
    let value = call(&mut runtime, "create", vec![]).unwrap();
    assert!(matches!(value, Data::ManagedReference { .. }));
    let root = runtime.try_root(value.clone()).unwrap();
    let depth = runtime.context().stack.len();
    assert!(
        runtime
            .context_mut()
            .call_proto_method(value.clone(), "fail", vec![])
            .is_err()
    );
    assert_eq!(runtime.context().stack.len(), depth);
    assert_eq!(
        runtime.context().inspect_protocol_value(&value).unwrap(),
        ProtocolValue::Foreign {
            type_tag: "Widget".into(),
            handle: 42
        }
    );
    assert_eq!(
        call(&mut runtime, "use", vec![value.clone()]),
        Some(Data::Int(42))
    );
    let other = runtime
        .context_mut()
        .call_proto_method(value.clone(), "other", vec![])
        .unwrap()
        .unwrap();
    assert!(matches!(other, Data::ManagedReference { .. }));
    let other_root = runtime.try_root(other.clone()).unwrap();
    assert_eq!(
        runtime
            .context_mut()
            .call_proto_method(other, "read", vec![])
            .unwrap(),
        Some(Data::Int(7))
    );
    drop(other_root);
    runtime.context_mut().collect_garbage().unwrap();
    assert_eq!(*finalized.borrow(), vec![Data::Int(7)]);
    drop(root);
    runtime.context_mut().collect_garbage().unwrap();
    runtime.context_mut().collect_garbage().unwrap();
    assert_eq!(*finalized.borrow(), vec![Data::Int(7), Data::Int(42)]);
    assert!(runtime.context().inspect_protocol_value(&value).is_err());
}

#[test]
fn checked_boundary_rejects_scoped_unowned_and_cross_runtime_values() {
    let source =
        "@foreign(dispatcher=\"p.invoke\", type_tag=\"P\") proto P { fn read(ref self) -> int; }
         @intrinsic(name=\"host.view\") fn view(value: ref<int>);
         fn scoped() { let value = 1; view(ref(value)); }
         fn legacy() -> box<int> { box(1) }
         fn make() -> &int { &42 }";
    let mut first = runtime(source);
    first.register_native_function(
        "host.view",
        NativeSignature::new(vec![NativeType::Any], None),
        |context, args| {
            assert!(context.root_value(args[0].clone()).is_err());
            assert!(context.retain_reference(&args[0]).is_err());
            Ok(None)
        },
    );
    call(&mut first, "scoped", vec![]);
    let value = call(&mut first, "make", vec![]).unwrap();
    let mut second = runtime(source);
    assert!(second.try_root(value.clone()).is_err());
    assert!(second.context().retain_reference(&value).is_err());
    assert!(second.context().inspect_protocol_value(&value).is_err());
    let legacy = call(&mut first, "legacy", vec![]).unwrap();
    call(&mut second, "make", vec![]);
    call(&mut second, "legacy", vec![]);
    assert!(second.try_root(legacy.clone()).is_err());
    assert!(second.context().retain_reference(&legacy).is_err());
    let borrowed = first.context_mut().alloc_foreign_ref("P", 1).unwrap();
    assert!(
        first
            .context()
            .retain_reference(&borrowed)
            .unwrap_err()
            .to_string()
            .contains("owned foreign lifetime")
    );
    assert!(first.context().inspect_protocol_value(&borrowed).is_err());
    assert!(
        first
            .context()
            .foreign_method_argument_count("missing", 0)
            .is_err()
    );
    assert!(
        first
            .context()
            .foreign_method_argument_count("P", 99)
            .is_err()
    );
}

#[test]
fn foreign_metadata_disambiguates_receiver_and_declared_sibling_interfaces() {
    let mut runtime = runtime(
        "@foreign(dispatcher=\"a.invoke\", type_tag=\"A\") proto A { fn read(ref self); }
         @foreign(dispatcher=\"b.invoke\", type_tag=\"B\") proto B { fn read(ref self); }
         @foreign(dispatcher=\"host.invoke\", type_tag=\"Host\")
         proto Host { fn pass(ref self, same: &Host, a: &A, b: ?&B, n: int); }",
    );
    assert_eq!(
        runtime
            .context()
            .foreign_method_argument_count("Host", 0)
            .unwrap(),
        4
    );
    assert_eq!(
        runtime
            .context()
            .foreign_method_argument_tags("Host", 0)
            .unwrap(),
        vec![
            Some("Host".into()),
            Some("A".into()),
            Some("B".into()),
            None
        ]
    );
    let conflicting = p7::compile(
        "@foreign(dispatcher=\"host.invoke\", type_tag=\"Host\")
         proto Host { fn pass(ref self, n: int); }"
            .into(),
    )
    .unwrap();
    runtime.load_module(conflicting);
    assert!(
        runtime
            .context()
            .foreign_method_argument_count("Host", 0)
            .is_err()
    );
}

#[test]
fn reentrant_protocol_results_are_temporary_roots_and_errors_restore_frames() {
    let mut runtime = runtime(
        "proto Action { fn get(ref self) -> &int; fn fail(ref self) -> int; }
         struct[Action] Provider() {
             fn get(ref self) -> &int { &42 }
             fn fail(ref self) -> int { let items = [1]; items[2] }
         }
         @intrinsic(name=\"host.use\") fn use(value: &Action) -> int;
         fn entry() -> int { use(&Provider()) }
         fn read(value: &int) -> int { *value }",
    );
    let calls = Rc::new(Cell::new(0));
    let callback_calls = calls.clone();
    runtime.register_native_function(
        "host.use",
        NativeSignature::new(vec![NativeType::ManagedReference], Some(NativeType::Int)),
        move |context, args| {
            let depth = context.stack.len();
            assert!(
                context
                    .call_proto_method(args[0].clone(), "fail", vec![])
                    .is_err()
            );
            assert_eq!(context.stack.len(), depth);
            let value = context
                .call_proto_method(args[0].clone(), "get", vec![])?
                .unwrap();
            context.collect_garbage()?;
            context.push_function("read", vec![value]);
            context.resume()?;
            callback_calls.set(callback_calls.get() + 1);
            Ok(context.stack.last_mut().unwrap().stack.pop())
        },
    );
    assert_eq!(call(&mut runtime, "entry", vec![]), Some(Data::Int(42)));
    assert_eq!(calls.get(), 1);
    runtime.context_mut().collect_garbage().unwrap();
    assert_eq!(runtime.context().box_heap.live_count(), 0);
}
