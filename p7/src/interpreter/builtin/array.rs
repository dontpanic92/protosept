use crate::{
    errors::RuntimeError,
    interpreter::context::{Context, ContextResult, Data},
};

pub(crate) fn array_new(ctx: &mut Context) -> ContextResult<()> {
    // Pop element count from stack
    let element_count_data = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::Other(
            "array.new: missing element count".to_string(),
        ))?;

    let element_count = match element_count_data {
        Data::Int(count) => {
            if count < 0 {
                return Err(RuntimeError::Other(format!(
                    "array.new: element count must be non-negative, found {}",
                    count
                )));
            }
            count as u32
        }
        _ => {
            return Err(RuntimeError::Other(format!(
                "array.new: element count must be int, found {:?}",
                element_count_data
            )));
        }
    };

    // Pop element_count values from stack and create an array
    let mut elements = Vec::new();
    for _ in 0..element_count {
        if let Some(elem) = ctx.stack_frame_mut()?.stack.pop() {
            elements.push(elem);
        } else {
            return Err(RuntimeError::StackUnderflow);
        }
    }
    // Elements were popped in reverse order, so reverse them
    elements.reverse();
    ctx.stack_frame_mut()?.stack.push(Data::array(elements));
    Ok(())
}

pub(crate) fn array_index(ctx: &mut Context) -> ContextResult<()> {
    // Pop index from stack
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop array from stack
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match (array, index) {
        (Data::Array(elements), Data::Int(idx)) => {
            // Check for negative index
            if idx < 0 {
                return Err(RuntimeError::Other(format!(
                    "Array index out of bounds: negative index {}",
                    idx
                )));
            }

            // Check bounds
            if (idx as usize) >= elements.len() {
                return Err(RuntimeError::Other(format!(
                    "Array index out of bounds: index {} >= length {}",
                    idx,
                    elements.len()
                )));
            }

            // Push element at index
            let element = elements[idx as usize].clone();
            ctx.stack_frame_mut()?.stack.push(element);
            Ok(())
        }
        (Data::Array(_), _) => Err(RuntimeError::Other(
            "array.index: index must be an integer".to_string(),
        )),
        _ => Err(RuntimeError::Other(
            "array.index: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_get(ctx: &mut Context) -> ContextResult<()> {
    // Pop index from stack
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop array from stack
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match (array, index) {
        (Data::Array(elements), Data::Int(idx)) => {
            if idx < 0 || (idx as usize) >= elements.len() {
                ctx.stack_frame_mut()?.stack.push(Data::Null);
                return Ok(());
            }

            let element = elements[idx as usize].clone();
            ctx.stack_frame_mut()?.stack.push(Data::some(element));
            Ok(())
        }
        (Data::Array(_), _) => Err(RuntimeError::Other(
            "array.get: index must be an integer".to_string(),
        )),
        _ => Err(RuntimeError::Other(
            "array.get: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_len(ctx: &mut Context) -> ContextResult<()> {
    // Pop array from stack (self parameter)
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            let len = elements.len() as i64;
            ctx.stack_frame_mut()?.stack.push(Data::Int(len));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.len: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_slice(ctx: &mut Context) -> ContextResult<()> {
    // Pop end index from stack
    let end = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop start index from stack
    let start = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop array from stack
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match (array, start, end) {
        (Data::Array(elements), Data::Int(start_idx), Data::Int(end_idx)) => {
            let len = elements.len() as i64;

            // Clamp start and end indices
            let clamped_start = start_idx.max(0).min(len) as usize;
            let clamped_end = end_idx.max(0).min(len) as usize;

            // Create slice (empty if start >= end)
            let sliced_elements = if clamped_start >= clamped_end {
                Vec::new()
            } else {
                elements[clamped_start..clamped_end]
                    .iter()
                    .cloned()
                    .map(|element| ctx.copy_value(element))
                    .collect::<ContextResult<Vec<_>>>()?
            };

            ctx.stack_frame_mut()?
                .stack
                .push(Data::array(sliced_elements));
            Ok(())
        }
        (Data::Array(_), _, _) => Err(RuntimeError::Other(
            "array.slice: start and end indices must be integers".to_string(),
        )),
        _ => Err(RuntimeError::Other(
            "array.slice: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_push(ctx: &mut Context) -> ContextResult<()> {
    // Pop element to push from stack
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop box reference from stack
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    ctx.mutate_location(box_ref, |value| match value {
        Data::Array(elements) => {
            std::rc::Rc::make_mut(elements).push(elem);
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.push: expected an array location".into(),
        )),
    })
}

pub(crate) fn array_extend(ctx: &mut Context) -> ContextResult<()> {
    let source = pop_array(ctx, "array.extend source")?;
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    ctx.mutate_location(box_ref, |value| match value {
        Data::Array(destination) => {
            std::rc::Rc::make_mut(destination).extend(source.iter().cloned());
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.extend: expected an array location".into(),
        )),
    })
}

pub(crate) fn array_extend_value(ctx: &mut Context) -> ContextResult<()> {
    let source = pop_array(ctx, "array.extend_value source")?;
    let destination = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match destination {
        Data::Array(mut destination) => {
            std::rc::Rc::make_mut(&mut destination).extend(source.iter().cloned());
            ctx.stack_frame_mut()?.stack.push(Data::Array(destination));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.extend_value: receiver must be a value array".into(),
        )),
    }
}

pub(crate) fn array_extend_literal(ctx: &mut Context, count: u32) -> ContextResult<()> {
    let elements = pop_array_elements(ctx, count, "array.extend literal")?;
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    ctx.mutate_location(box_ref, |value| match value {
        Data::Array(destination) => {
            std::rc::Rc::make_mut(destination).extend(elements);
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.extend literal: expected an array location".into(),
        )),
    })
}

pub(crate) fn array_extend_literal_value(ctx: &mut Context, count: u32) -> ContextResult<()> {
    let elements = pop_array_elements(ctx, count, "array.extend literal")?;
    let destination = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match destination {
        Data::Array(mut destination) => {
            std::rc::Rc::make_mut(&mut destination).extend(elements);
            ctx.stack_frame_mut()?.stack.push(Data::Array(destination));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.extend literal: receiver must be a value array".into(),
        )),
    }
}

fn pop_array(ctx: &mut Context, label: &str) -> ContextResult<std::rc::Rc<Vec<Data>>> {
    match ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?
    {
        Data::Array(elements) => Ok(elements),
        other => Err(RuntimeError::Other(format!(
            "{label}: expected array, got {other:?}"
        ))),
    }
}

fn pop_array_elements(ctx: &mut Context, count: u32, label: &str) -> ContextResult<Vec<Data>> {
    let stack = &mut ctx.stack_frame_mut()?.stack;
    if stack.len() < count as usize + 1 {
        return Err(RuntimeError::Other(format!(
            "{label}: stack has too few elements"
        )));
    }
    let start = stack.len() - count as usize;
    Ok(stack.drain(start..).collect())
}

pub(crate) fn array_clear(ctx: &mut Context) -> ContextResult<()> {
    // Pop box reference from stack
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    ctx.mutate_location(box_ref, |value| match value {
        Data::Array(elements) => {
            std::rc::Rc::make_mut(elements).clear();
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.clear: expected an array location".into(),
        )),
    })
}

pub(crate) fn array_pop(ctx: &mut Context) -> ContextResult<()> {
    // Pop box reference from stack
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    let value = ctx.mutate_location(box_ref, |value| match value {
        Data::Array(elements) => Ok(std::rc::Rc::make_mut(elements).pop()),
        _ => Err(RuntimeError::Other(
            "array.pop: expected an array location".into(),
        )),
    })?;
    ctx.stack_frame_mut()?
        .stack
        .push(value.map(Data::some).unwrap_or(Data::Null));
    Ok(())
}

/// Value-array element setter for `xs[i] = v` where `xs` is a non-boxed
/// (value) array held in a mutable place. Pops `[array, index, value]`,
/// applies the write via copy-on-write, and pushes the **modified array** so
/// codegen can store it back into the place. TRAPs on out-of-bounds (matching
/// trap-indexing semantics for `xs[i] = v`).
pub(crate) fn array_set_in_place(ctx: &mut Context) -> ContextResult<()> {
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match (array, index) {
        (Data::Array(mut elements), Data::Int(idx)) => {
            let vec = std::rc::Rc::make_mut(&mut elements);
            if idx < 0 || (idx as usize) >= vec.len() {
                return Err(RuntimeError::Other(format!(
                    "array index {} out of bounds (len {})",
                    idx,
                    vec.len()
                )));
            }
            vec[idx as usize] = elem;
            ctx.stack_frame_mut()?.stack.push(Data::Array(elements));
            Ok(())
        }
        (Data::Array(_), _) => Err(RuntimeError::Other(
            "array.set_in_place: index must be an integer".to_string(),
        )),
        _ => Err(RuntimeError::Other(
            "array.set_in_place: first argument must be a value array".to_string(),
        )),
    }
}

/// Value-array `push`: pops `[array, elem]`, pushes the modified array.
pub(crate) fn array_push_value(ctx: &mut Context) -> ContextResult<()> {
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match array {
        Data::Array(mut elements) => {
            std::rc::Rc::make_mut(&mut elements).push(elem);
            ctx.stack_frame_mut()?.stack.push(Data::Array(elements));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.push_value: receiver must be a value array".to_string(),
        )),
    }
}

/// Value-array `clear`: pops `[array]`, pushes the modified (empty) array.
pub(crate) fn array_clear_value(ctx: &mut Context) -> ContextResult<()> {
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match array {
        Data::Array(mut elements) => {
            std::rc::Rc::make_mut(&mut elements).clear();
            ctx.stack_frame_mut()?.stack.push(Data::Array(elements));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.clear_value: receiver must be a value array".to_string(),
        )),
    }
}

/// Value-array `insert`: pops `[array, index, elem]`, pushes the modified array.
pub(crate) fn array_insert_value(ctx: &mut Context) -> ContextResult<()> {
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match (array, index) {
        (Data::Array(mut elements), Data::Int(idx)) => {
            let vec = std::rc::Rc::make_mut(&mut elements);
            let len = vec.len() as i64;
            let clamped = idx.max(0).min(len) as usize;
            vec.insert(clamped, elem);
            ctx.stack_frame_mut()?.stack.push(Data::Array(elements));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.insert_value: invalid arguments".to_string(),
        )),
    }
}

/// Value-array `pop`: pops `[array]`, pushes `[popped ?T, modified array]`.
pub(crate) fn array_pop_value(ctx: &mut Context) -> ContextResult<()> {
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match array {
        Data::Array(mut elements) => {
            let popped = std::rc::Rc::make_mut(&mut elements).pop();
            let popped = match popped {
                Some(elem) => Data::some(elem),
                None => Data::Null,
            };
            ctx.stack_frame_mut()?.stack.push(popped);
            ctx.stack_frame_mut()?.stack.push(Data::Array(elements));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.pop_value: receiver must be a value array".to_string(),
        )),
    }
}

/// Value-array `remove`: pops `[array, index]`, pushes `[removed ?T, modified array]`.
pub(crate) fn array_remove_value(ctx: &mut Context) -> ContextResult<()> {
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match (array, index) {
        (Data::Array(mut elements), Data::Int(idx)) => {
            let vec = std::rc::Rc::make_mut(&mut elements);
            let removed = if idx < 0 || (idx as usize) >= vec.len() {
                Data::Null
            } else {
                Data::some(vec.remove(idx as usize))
            };
            ctx.stack_frame_mut()?.stack.push(removed);
            ctx.stack_frame_mut()?.stack.push(Data::Array(elements));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.remove_value: invalid arguments".to_string(),
        )),
    }
}

pub(crate) fn array_set(ctx: &mut Context) -> ContextResult<()> {
    // Pop element to set from stack
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop index from stack
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    // Pop box reference from stack
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    let Data::Int(index) = index else {
        return Err(RuntimeError::Other(
            "array.set: index must be an integer".into(),
        ));
    };
    let previous = ctx.mutate_location(box_ref, |value| match value {
        Data::Array(elements) => {
            let elements = std::rc::Rc::make_mut(elements);
            Ok(if index >= 0 && (index as usize) < elements.len() {
                Data::some(std::mem::replace(&mut elements[index as usize], elem))
            } else {
                Data::Null
            })
        }
        _ => Err(RuntimeError::Other(
            "array.set: expected an array location".into(),
        )),
    })?;
    ctx.stack_frame_mut()?.stack.push(previous);
    Ok(())
}

pub(crate) fn array_insert(ctx: &mut Context) -> ContextResult<()> {
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    let Data::Int(index) = index else {
        return Err(RuntimeError::Other(
            "array.insert: index must be an integer".into(),
        ));
    };
    ctx.mutate_location(box_ref, |value| match value {
        Data::Array(elements) => {
            let elements = std::rc::Rc::make_mut(elements);
            elements.insert(index.max(0).min(elements.len() as i64) as usize, elem);
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.insert: expected an array location".into(),
        )),
    })
}

pub(crate) fn array_remove(ctx: &mut Context) -> ContextResult<()> {
    let index = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let box_ref = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    let Data::Int(index) = index else {
        return Err(RuntimeError::Other(
            "array.remove: index must be an integer".into(),
        ));
    };
    let removed = ctx.mutate_location(box_ref, |value| match value {
        Data::Array(elements) => {
            let elements = std::rc::Rc::make_mut(elements);
            Ok(if index >= 0 && (index as usize) < elements.len() {
                Data::some(elements.remove(index as usize))
            } else {
                Data::Null
            })
        }
        _ => Err(RuntimeError::Other(
            "array.remove: expected an array location".into(),
        )),
    })?;
    ctx.stack_frame_mut()?.stack.push(removed);
    Ok(())
}

pub(crate) fn array_index_of(ctx: &mut Context) -> ContextResult<()> {
    // Pop elem (search target), then self (array)
    let elem = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            let mut found = -1i64;
            for (i, e) in elements.iter().enumerate() {
                if ctx.values_equal(e, &elem)? {
                    found = i as i64;
                    break;
                }
            }
            ctx.stack_frame_mut()?.stack.push(Data::Int(found));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.index_of: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_join(ctx: &mut Context) -> ContextResult<()> {
    let sep = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match (array, sep) {
        (Data::Array(elements), Data::String(separator)) => {
            let strs: Vec<String> = elements
                .iter()
                .map(|e| match e {
                    Data::String(s) => s.to_string(),
                    _ => String::new(),
                })
                .collect();
            ctx.stack_frame_mut()?
                .stack
                .push(Data::string(strs.join(separator.as_ref())));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.join: expected (array<string>, string)".to_string(),
        )),
    }
}

// --- Higher-order array functions ---

pub(crate) fn array_map(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            let mut results = Vec::with_capacity(elements.len());
            for elem in elements.iter() {
                let result = ctx.call_closure(&closure, vec![elem.clone()])?;
                results.push(result);
            }
            ctx.stack_frame_mut()?.stack.push(Data::array(results));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.map: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_filter(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            let mut results = Vec::new();
            for elem in elements.iter() {
                let result = ctx.call_closure(&closure, vec![elem.clone()])?;
                if result == Data::Int(1) {
                    results.push(ctx.copy_value(elem.clone())?);
                }
            }
            ctx.stack_frame_mut()?.stack.push(Data::array(results));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.filter: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_reduce(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let init = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            let mut acc = init;
            for elem in elements.iter() {
                acc = ctx.call_closure(&closure, vec![acc, elem.clone()])?;
            }
            ctx.stack_frame_mut()?.stack.push(acc);
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.reduce: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_for_each(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            for elem in elements.iter() {
                ctx.call_closure_void(&closure, vec![elem.clone()])?;
            }
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.for_each: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_find(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            for elem in elements.iter() {
                let result = ctx.call_closure(&closure, vec![elem.clone()])?;
                if result == Data::Int(1) {
                    ctx.stack_frame_mut()?.stack.push(Data::some(elem.clone()));
                    return Ok(());
                }
            }
            ctx.stack_frame_mut()?.stack.push(Data::Null);
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.find: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_any(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            for elem in elements.iter() {
                let result = ctx.call_closure(&closure, vec![elem.clone()])?;
                if result == Data::Int(1) {
                    ctx.stack_frame_mut()?.stack.push(Data::Int(1));
                    return Ok(());
                }
            }
            ctx.stack_frame_mut()?.stack.push(Data::Int(0));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.any: first argument must be an array".to_string(),
        )),
    }
}

pub(crate) fn array_all(ctx: &mut Context) -> ContextResult<()> {
    let closure = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let array = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;

    match array {
        Data::Array(elements) => {
            for elem in elements.iter() {
                let result = ctx.call_closure(&closure, vec![elem.clone()])?;
                if result != Data::Int(1) {
                    ctx.stack_frame_mut()?.stack.push(Data::Int(0));
                    return Ok(());
                }
            }
            ctx.stack_frame_mut()?.stack.push(Data::Int(1));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "array.all: first argument must be an array".to_string(),
        )),
    }
}
