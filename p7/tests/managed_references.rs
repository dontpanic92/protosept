use p7::interpreter::context::{Context, Data};
use p7::interpreter::native::{NativeSignature, NativeType};

fn context(source: &str) -> Context {
    let module = p7::compile(source.into()).expect("compile");
    let module = p7::bytecode::Module::from_bytes(&module.to_bytes()).expect("serialize");
    let mut context = Context::new();
    context.load_module(module);
    context
}

fn call(context: &mut Context, name: &str, args: Vec<Data>) -> Option<Data> {
    context.push_function(name, args);
    context.resume().expect("execute");
    context.stack[0].stack.pop()
}

#[test]
fn projected_protocol_and_closure_roots_survive_gc() {
    let mut context = context(
        "proto Readable { fn get(ref self) -> int; }
         struct[Readable] Point(pub x: int) { fn get(ref self) -> int { self.x } }
         struct Holder(pub point: Point);
         fn make() -> &Readable {
             let mut holder = Holder(Point(1));
             let r = &holder.point as &Readable;
             holder = Holder(Point(42));
             r
         }
         fn read(r: &Readable) -> int { r.get() }
         fn capture() -> fn() -> int { let r = make(); () => r.get() }
         fn invoke(f: fn() -> int) -> int { f() }",
    );
    for (creator, reader) in [("make", "read"), ("capture", "invoke")] {
        let value = call(&mut context, creator, vec![]).unwrap();
        let root = context.add_external_root(value.clone());
        context.collect_garbage().unwrap();
        assert_eq!(call(&mut context, reader, vec![value]), Some(Data::Int(42)));
        context.remove_external_root(root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0);
    }
}

#[test]
fn unreachable_script_struct_reference_cycles_release_cells() {
    let mut context = context(
        "struct Node(pub next: ?&Node);
         fn make() -> &?&Node {
             let mut node = Node(null);
             node.next = &node;
             &node.next
         }",
    );
    let value = call(&mut context, "make", vec![]).unwrap();
    let root = context.add_external_root(value);
    context.collect_garbage().unwrap();
    assert_eq!(context.box_heap.live_count(), 1);
    context.remove_external_root(root);
    context.collect_garbage().unwrap();
    assert_eq!(context.box_heap.live_count(), 0);
}

#[test]
fn nested_scoped_collections_and_map_entries_write_through() {
    let mut context = context(
        "fn entry() -> int {
             let mut matrix = [[1]];
             {
                 let v = refmut(matrix[0][0]);
                 *v = 7;
             };
             matrix.push([2]);
             let mut entries = {\"key\": 1};
             {
                 let v = refmut(entries[\"key\"]);
                 *v += matrix[0][0];
             };
             entries[\"key\"]
         }",
    );
    assert_eq!(call(&mut context, "entry", vec![]), Some(Data::Int(8)));
}

#[test]
fn collections_of_references_and_cross_module_generics_preserve_identity() {
    let mut provider = p7::InMemoryModuleProvider::new();
    provider.add_module(
        "shared".into(),
        "pub fn identity<T>(value: T) -> T { value }
         pub fn make() -> &int { let mut value = 1; &value }"
            .into(),
    );
    let module = p7::compile_with_provider(
        "import shared;
         fn entry() -> int {
             let r = shared.make();
             let items = [shared.identity<&int>(r)];
             let entries = {\"item\": r};
             *items[0] = 42;
             if items[0] == r { *entries[\"item\"] } else { 0 }
         }"
        .into(),
        Box::new(provider),
    )
    .unwrap();
    assert_eq!(p7::run(module, "entry").unwrap(), Data::Int(42));
}

#[test]
fn reentrant_invalidation_traps_and_releases_guards_after_host_failure() {
    let mut context = context(
        "@intrinsic(name=\"host.invoke\") fn invoke(f: fn() -> unit);
         fn make() -> &array<int> { &[1] }
         fn conflict(items: &array<int>) {
             let view = ref(items[0]);
             invoke(() => items.push(2));
         }
         fn healthy(items: &array<int>) -> int { items.push(3); items.len() }",
    );
    context.register_native_function(
        "host.invoke",
        NativeSignature::new(vec![NativeType::Closure], None),
        |context, args| {
            context.call_closure_void(&args[0], vec![])?;
            Ok(None)
        },
    );
    let items = call(&mut context, "make", vec![]).unwrap();
    let root = context.add_external_root(items.clone());
    context.push_function("conflict", vec![items.clone()]);
    assert!(
        context
            .resume()
            .unwrap_err()
            .to_string()
            .contains("scoped element view")
    );
    assert_eq!(
        call(&mut context, "healthy", vec![items]),
        Some(Data::Int(2))
    );
    context.remove_external_root(root);
}

#[test]
fn native_results_cannot_launder_views_and_foreign_runtime_references_are_rejected() {
    let source = "@intrinsic(name=\"host.identity\") fn identity(value: ref<int>) -> &int;
         fn invalid() -> &int { let value = 1; identity(ref(value)) }
         fn make() -> &int { &42 }
         fn read(value: &int) -> int { *value }";
    let mut first = context(source);
    first.register_native_function(
        "host.identity",
        NativeSignature::new(vec![NativeType::Any], Some(NativeType::Any)),
        |_, args| Ok(Some(args[0].clone())),
    );
    first.push_function("invalid", vec![]);
    assert!(
        first
            .resume()
            .unwrap_err()
            .to_string()
            .contains("scoped views")
    );
    let reference = call(&mut first, "make", vec![]).unwrap();
    let mut second = context(source);
    second.push_function("read", vec![reference]);
    assert!(
        second
            .resume()
            .unwrap_err()
            .to_string()
            .contains("different runtime")
    );
}

#[test]
fn scoped_guards_release_on_break_continue_and_throw() {
    let mut context = context(
        "fn throwing(items: &array<int>) { let v = ref(items[0]); throw 1; }
         fn entry() -> int {
             let mut items = [1];
             loop { let v = ref(items[0]); break; }
             let mut n = 0;
             while n < 2 { let v = ref(items[0]); n += 1; continue; }
             let r = &items;
             try throwing(r) else { _ => {} };
             r.push(2);
             items.len()
         }",
    );
    assert_eq!(call(&mut context, "entry", vec![]), Some(Data::Int(2)));
}

#[test]
fn copy_storage_and_method_argument_replacement_preserve_places() {
    let mut context = context(
        "struct[Copy] Point(pub x: int) {
             fn increase(refmut self, amount: int) { self.x += amount; }
         }
         fn replace(value: &Point) -> int { *value = Point(40); 2 }
         let ANSWER: int = 42;
         fn entry() -> int {
             let mut a = Point(1);
             let r = &a;
             let mut b = a;
             let other = &b;
             a.increase(replace(r));
             let mut items = [1];
             let collection = &items;
             collection[0] = 7;
             if r != other && b.x == 1 && *ref(ANSWER) == a.x { items[0] } else { 0 }
         }",
    );
    assert_eq!(call(&mut context, "entry", vec![]), Some(Data::Int(7)));
}

#[test]
fn implicit_element_method_borrow_is_guarded_before_evaluating_arguments() {
    let mut context = context(
        "struct Point(pub x: int) { fn increase(refmut self, n: int) { self.x += n; } }
         fn grow(items: &array<Point>) -> int { items.push(Point(2)); 1 }
         fn entry() {
             let mut items = [Point(1)];
             let alias = &items;
             items[0].increase(grow(alias));
         }",
    );
    context.push_function("entry", vec![]);
    assert!(
        context
            .resume()
            .unwrap_err()
            .to_string()
            .contains("scoped element view")
    );
}

#[test]
fn owned_foreign_reference_keeps_finalizer_and_dispatch_contract() {
    use std::{cell::Cell, rc::Rc};
    let mut context = context(
        "@foreign(dispatcher=\"owner.invoke\", finalizer=\"owner.release\", type_tag=\"Owner\")
         proto Owner { fn read(ref self) -> int; }
         @intrinsic(name=\"owner.make\") fn owned() -> box<Owner>;
         fn make() -> &Owner { owned() }
         fn read(value: &Owner) -> int { value.read() }",
    );
    let finalized = Rc::new(Cell::new(0));
    let calls = finalized.clone();
    context.register_host_function("owner.make".into(), |context| {
        context.push_foreign("Owner", 42)
    });
    context.register_host_function("owner.release".into(), move |context| {
        assert_eq!(
            context.stack_frame_mut()?.stack.pop(),
            Some(Data::string("Owner"))
        );
        assert_eq!(context.stack_frame_mut()?.stack.pop(), Some(Data::Int(42)));
        calls.set(calls.get() + 1);
        Ok(())
    });
    context.register_host_function("owner.invoke".into(), |context| {
        for _ in 0..4 {
            context.stack_frame_mut()?.stack.pop();
        }
        let handle = context.pop_foreign("Owner")?;
        context.stack_frame_mut()?.stack.push(Data::Int(handle));
        Ok(())
    });
    let value = call(&mut context, "make", vec![]).unwrap();
    let root = context.add_external_root(value.clone());
    context.collect_garbage().unwrap();
    assert_eq!(finalized.get(), 0);
    assert_eq!(call(&mut context, "read", vec![value]), Some(Data::Int(42)));
    context.remove_external_root(root);
    context.collect_garbage().unwrap();
    assert_eq!(finalized.get(), 1);
}

#[test]
fn exposed_noncopy_patterns_and_recursive_view_retention_are_rejected() {
    for (source, expected) in [
        (
            "struct Point(pub x: int); struct Holder(pub point: Point);
         fn entry() { let mut h = Holder(Point(1)); let r = &h; let Holder(p) = h; }",
            "address-exposed storage",
        ),
        (
            "struct Point(pub x: int); struct Holder(pub point: Point);
         fn entry() { let r = &Holder(Point(1)); match r { Holder(p) => {} }; }",
            "addressed pattern source",
        ),
        (
            "fn entry() { let value = 1; let mut mixed = (ref(value), 2); let r = &mixed; }",
            "non-escapable borrowed view",
        ),
        (
            "proto P { fn get(ref self) -> int; }
         struct[P] Point(pub x: int) { fn get(ref self) -> int { self.x } }
         fn entry() { let mut p = Point(1); let v: refmut<P> = refmut(p); }",
            "refmut",
        ),
        (
            "fn entry() { let mut items = [1]; let v = ref(items); v.push(2); }",
            "read-only view",
        ),
    ] {
        let error = p7::compile(source.into()).unwrap_err();
        assert!(error.to_string().contains(expected), "{source}: {error}");
    }
}

#[test]
fn nested_scoped_views_keep_value_equality() {
    let mut context = context(
        "fn entry() -> bool {
             let a = 1;
             let b = 1;
             let first = (ref(a), 2);
             let second = (ref(b), 2);
             first == second
         }",
    );
    assert_eq!(call(&mut context, "entry", vec![]), Some(Data::Int(1)));
}

#[test]
fn unowned_foreign_cells_cannot_be_promoted_to_safe_references() {
    let mut context = context(
        "@foreign(dispatcher=\"owner.invoke\", type_tag=\"Owner\")
         proto Owner { fn read(ref self) -> int; }
         @intrinsic(name=\"host.unowned\") fn unowned() -> box<Owner>;
         fn entry() -> &Owner { unowned() }",
    );
    context.register_native_function(
        "host.unowned",
        NativeSignature::new(vec![], Some(NativeType::Foreign)),
        |context, _| {
            let (idx, generation) = context.box_heap.alloc(Data::Foreign {
                type_tag: "Owner".into(),
                handle: 1,
                owned: false,
                handle_generation: None,
            });
            Ok(Some(Data::BoxRef { idx, generation }))
        },
    );
    context.push_function("entry", vec![]);
    let error = context.resume().unwrap_err();
    assert!(
        error.to_string().contains("owned foreign lifetime"),
        "{error}"
    );
}

#[test]
fn nested_protocol_callbacks_capture_owned_values_not_synthetic_receivers() {
    p7::compile(
        "@foreign(dispatcher=\"host.invoke\", type_tag=\"Host\")
         proto Host { fn with_body(refmut self, body: box<Action>); }
         @foreign(dispatcher=\"action.invoke\", type_tag=\"Action\")
         proto Action { fn invoke(self: &Self); }
         struct Screen(pub count: int) {
             fn render(self: &Self, host: box<Host>) {
                 host.with_body(() => { host.with_body(() => { self.count += 1; }); });
             }
         }"
        .into(),
    )
    .expect("nested foreign SAM captures are retainable");

    for receiver in ["ref self", "refmut self", "self: &Self"] {
        let source = format!(
            "proto Action {{ fn invoke({receiver}); }}
             proto Factory {{ fn make(ref self) -> box<Action>; }}
             proto Counter {{ fn add(refmut self); }}
             struct[Counter] Host(pub count: &int) {{
                 fn add(refmut self) {{ *self.count += 10; }}
             }}
             struct Screen(pub count: int) {{
                 fn factory(self: &Self, host: box<Counter>) -> box<Factory> {{
                     () => (() => {{ host.add(); self.count += 1; }})
                 }}
             }}
             fn make() -> (box<Factory>, &Screen, &int) {{
                 let screen = &Screen(0);
                 let count = &0;
                 (screen.factory(box(Host(count))), screen, count)
             }}
             fn nested(factory: box<Factory>) -> box<Action> {{ factory.make() }}
             fn run(action: box<Action>) {{ action.invoke(); }}
             fn read(screen: &Screen, count: &int) -> int {{ screen.count + *count }}"
        );
        let mut context = context(&source);
        let Data::Tuple(values) = call(&mut context, "make", vec![]).unwrap() else {
            panic!("expected tuple");
        };
        let action = call(&mut context, "nested", vec![values[0].clone()]).unwrap();
        let root = context.add_external_root(action.clone());
        context.collect_garbage().unwrap();
        call(&mut context, "run", vec![action]);
        assert_eq!(
            call(
                &mut context,
                "read",
                vec![values[1].clone(), values[2].clone()]
            ),
            Some(Data::Int(11)),
            "{receiver}"
        );
        context.remove_external_root(root);
        context.collect_garbage().unwrap();
        assert_eq!(context.box_heap.live_count(), 0, "{receiver}");
    }
}

#[test]
fn nested_ordinary_callbacks_keep_owned_sam_captures() {
    let mut context = context(
        "proto Factory { fn make(ref self) -> fn() -> int; }
         fn make() -> box<Factory> {
             let count = &1;
             () => (() => { *count += 1; *count })
         }
         fn nested(factory: box<Factory>) -> fn() -> int { factory.make() }
         fn run(action: fn() -> int) -> int { action() }",
    );
    let factory = call(&mut context, "make", vec![]).unwrap();
    let action = call(&mut context, "nested", vec![factory]).unwrap();
    let root = context.add_external_root(action.clone());
    context.collect_garbage().unwrap();
    assert_eq!(
        call(&mut context, "run", vec![action.clone()]),
        Some(Data::Int(2))
    );
    assert_eq!(call(&mut context, "run", vec![action]), Some(Data::Int(3)));
    context.remove_external_root(root);
    context.collect_garbage().unwrap();
    assert_eq!(context.box_heap.live_count(), 0);
}

#[test]
fn nested_protocol_callbacks_still_reject_borrowed_captures() {
    for view in ["ref<int>", "refmut<int>", "(int, ref<int>)"] {
        let source = format!(
            "proto Action {{ fn invoke(self: &Self); }}
             proto Factory {{ fn make(ref self) -> box<Action>; }}
             fn invalid(view: {view}) -> box<Factory> {{
                 () => (() => {{ let copy = view; }})
             }}"
        );
        let error = p7::compile(source).unwrap_err();
        assert!(
            error.to_string().contains("non-escapable borrowed view"),
            "{view}: {error}"
        );
    }
}

#[test]
fn protocol_closure_captures_preserve_copy_and_retained_capabilities() {
    let mut context = context(
        "proto Action { fn invoke(ref self) -> int; }
             proto Factory { fn get(ref self) -> &int; }
             struct[Copy] Point(pub x: int);
             fn make() -> box<Factory> {
                 let r = &42;
                 () => &*r
             }
             fn entry() -> int {
                 let mut point = Point(1);
                 let address = &point;
                 let action: box<Action> = () => point.x;
                 point = Point(2);
                 let factory = make();
                 action.invoke() + *factory.get()
             }",
    );
    assert_eq!(call(&mut context, "entry", vec![]), Some(Data::Int(43)));
    let error = p7::compile(
        "proto Action { fn invoke(ref self) -> int; }
             fn invalid(view: ref<int>) -> box<Action> { () => *view }"
            .into(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("non-escapable borrowed view"),
        "{error}"
    );
    let error =
        p7::compile("proto Invalid<T> { fn get(ref self) -> ?ref<T>; }".into()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot return a non-escapable borrowed view"),
        "{error}"
    );
}
