use crate::{
    errors::RuntimeError,
    interpreter::context::{Context, ContextResult, Data},
};

pub(crate) fn builtin_entry_script_dir(ctx: &mut Context) -> ContextResult<()> {
    match ctx.script_dir() {
        Some(dir) => {
            let dir_string = dir.to_string();
            ctx.stack_frame_mut()?
                .stack
                .push(Data::some(Data::string(dir_string)));
        }
        None => {
            ctx.stack_frame_mut()?.stack.push(Data::Null);
        }
    }
    Ok(())
}

pub(crate) fn display_int(ctx: &mut Context) -> ContextResult<()> {
    let value = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::Other(
            "display.int: missing value".to_string(),
        ))?;

    match value {
        Data::Int(v) => {
            ctx.stack_frame_mut()?
                .stack
                .push(Data::string(v.to_string()));
            Ok(())
        }
        _ => Err(RuntimeError::Other(format!(
            "display.int expected int, found {:?}",
            value
        ))),
    }
}

pub(crate) fn display_float(ctx: &mut Context) -> ContextResult<()> {
    let value = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::Other(
            "display.float: missing value".to_string(),
        ))?;

    match value {
        Data::Float(v) => {
            ctx.stack_frame_mut()?
                .stack
                .push(Data::string(v.to_string()));
            Ok(())
        }
        _ => Err(RuntimeError::Other(format!(
            "display.float expected float, found {:?}",
            value
        ))),
    }
}

pub(crate) fn display_bool(ctx: &mut Context) -> ContextResult<()> {
    let value = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::Other(
            "display.bool: missing value".to_string(),
        ))?;

    match value {
        Data::Int(v) => {
            let text = if v == 0 { "false" } else { "true" };
            ctx.stack_frame_mut()?.stack.push(Data::string(text));
            Ok(())
        }
        _ => Err(RuntimeError::Other(format!(
            "display.bool expected bool, found {:?}",
            value
        ))),
    }
}

pub(crate) fn display_char(ctx: &mut Context) -> ContextResult<()> {
    let value = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::Other(
            "display.char: missing value".to_string(),
        ))?;

    match value {
        Data::Int(v) => {
            let ch = char::from_u32(v as u32).ok_or_else(|| {
                RuntimeError::Other(format!(
                    "display.char expected valid unicode scalar, found {}",
                    v
                ))
            })?;
            ctx.stack_frame_mut()?
                .stack
                .push(Data::string(ch.to_string()));
            Ok(())
        }
        _ => Err(RuntimeError::Other(format!(
            "display.char expected char, found {:?}",
            value
        ))),
    }
}

pub(crate) fn display_unit(ctx: &mut Context) -> ContextResult<()> {
    let value = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::Other(
            "display.unit: missing value".to_string(),
        ))?;

    match value {
        Data::Int(_) => {
            ctx.stack_frame_mut()?.stack.push(Data::string("()"));
            Ok(())
        }
        _ => Err(RuntimeError::Other(format!(
            "display.unit expected unit, found {:?}",
            value
        ))),
    }
}

pub(crate) fn builtin_min(ctx: &mut Context) -> ContextResult<()> {
    let b = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let a = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match (a, b) {
        (Data::Int(a), Data::Int(b)) => {
            ctx.stack_frame_mut()?.stack.push(Data::Int(a.min(b)));
            Ok(())
        }
        (Data::Float(a), Data::Float(b)) => {
            ctx.stack_frame_mut()?.stack.push(Data::Float(a.min(b)));
            Ok(())
        }
        (Data::String(a), Data::String(b)) => {
            let smaller = if a.as_ref() <= b.as_ref() { a } else { b };
            ctx.stack_frame_mut()?.stack.push(Data::String(smaller));
            Ok(())
        }
        (a, b) => Err(RuntimeError::Other(format!(
            "min: arguments must be two values of the same orderable type \
             (int, float or string), found {:?} and {:?}",
            a, b
        ))),
    }
}

pub(crate) fn builtin_max(ctx: &mut Context) -> ContextResult<()> {
    let b = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let a = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match (a, b) {
        (Data::Int(a), Data::Int(b)) => {
            ctx.stack_frame_mut()?.stack.push(Data::Int(a.max(b)));
            Ok(())
        }
        (Data::Float(a), Data::Float(b)) => {
            ctx.stack_frame_mut()?.stack.push(Data::Float(a.max(b)));
            Ok(())
        }
        (Data::String(a), Data::String(b)) => {
            let larger = if a.as_ref() >= b.as_ref() { a } else { b };
            ctx.stack_frame_mut()?.stack.push(Data::String(larger));
            Ok(())
        }
        (a, b) => Err(RuntimeError::Other(format!(
            "max: arguments must be two values of the same orderable type \
             (int, float or string), found {:?} and {:?}",
            a, b
        ))),
    }
}

pub(crate) fn builtin_clamp(ctx: &mut Context) -> ContextResult<()> {
    let hi = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let lo = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    let value = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match (value, lo, hi) {
        (Data::Int(v), Data::Int(lo), Data::Int(hi)) => {
            if lo > hi {
                return Err(RuntimeError::Other(format!(
                    "clamp: lo ({}) must not exceed hi ({})",
                    lo, hi
                )));
            }
            ctx.stack_frame_mut()?
                .stack
                .push(Data::Int(v.clamp(lo, hi)));
            Ok(())
        }
        (Data::Float(v), Data::Float(lo), Data::Float(hi)) => {
            // `f64::clamp` panics on NaN bounds or `lo > hi`; report those as
            // runtime errors rather than aborting the host.
            if lo.is_nan() || hi.is_nan() || lo > hi {
                return Err(RuntimeError::Other(format!(
                    "clamp: lo ({}) must not exceed hi ({}) and neither may be NaN",
                    lo, hi
                )));
            }
            ctx.stack_frame_mut()?
                .stack
                .push(Data::Float(v.clamp(lo, hi)));
            Ok(())
        }
        (Data::String(v), Data::String(lo), Data::String(hi)) => {
            if lo.as_ref() > hi.as_ref() {
                return Err(RuntimeError::Other(format!(
                    "clamp: lo ({:?}) must not exceed hi ({:?})",
                    lo, hi
                )));
            }
            let clamped = if v.as_ref() < lo.as_ref() {
                lo
            } else if v.as_ref() > hi.as_ref() {
                hi
            } else {
                v
            };
            ctx.stack_frame_mut()?.stack.push(Data::String(clamped));
            Ok(())
        }
        (v, lo, hi) => Err(RuntimeError::Other(format!(
            "clamp: arguments must be three values of the same orderable type \
             (int, float or string), found {:?}, {:?} and {:?}",
            v, lo, hi
        ))),
    }
}

/// `sin(x: float) -> float` — radians, mirrors `f32::sin`. Internally
/// computed on `f64` so script `float` (f64) precision is preserved.
pub(crate) fn builtin_sin(ctx: &mut Context) -> ContextResult<()> {
    let x = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match x {
        Data::Float(v) => {
            ctx.stack_frame_mut()?.stack.push(Data::Float(v.sin()));
            Ok(())
        }
        _ => Err(RuntimeError::Other("sin: argument must be float".into())),
    }
}

pub(crate) fn builtin_cos(ctx: &mut Context) -> ContextResult<()> {
    let x = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match x {
        Data::Float(v) => {
            ctx.stack_frame_mut()?.stack.push(Data::Float(v.cos()));
            Ok(())
        }
        _ => Err(RuntimeError::Other("cos: argument must be float".into())),
    }
}

pub(crate) fn builtin_sqrt(ctx: &mut Context) -> ContextResult<()> {
    let x = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match x {
        Data::Float(v) => {
            ctx.stack_frame_mut()?.stack.push(Data::Float(v.sqrt()));
            Ok(())
        }
        _ => Err(RuntimeError::Other("sqrt: argument must be float".into())),
    }
}

pub(crate) fn builtin_to_radians(ctx: &mut Context) -> ContextResult<()> {
    let x = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match x {
        Data::Float(v) => {
            ctx.stack_frame_mut()?
                .stack
                .push(Data::Float(v.to_radians()));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "to_radians: argument must be float".into(),
        )),
    }
}

pub(crate) fn builtin_to_degrees(ctx: &mut Context) -> ContextResult<()> {
    let x = ctx
        .stack_frame_mut()?
        .stack
        .pop()
        .ok_or(RuntimeError::StackUnderflow)?;
    match x {
        Data::Float(v) => {
            ctx.stack_frame_mut()?
                .stack
                .push(Data::Float(v.to_degrees()));
            Ok(())
        }
        _ => Err(RuntimeError::Other(
            "to_degrees: argument must be float".into(),
        )),
    }
}
