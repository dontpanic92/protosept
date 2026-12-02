use std::collections::HashSet;

use super::Context;
use super::data::Data;
use crate::errors::RuntimeError;

impl Context {
    /// Mark-and-sweep garbage collector for the box heap.
    ///
    /// Storage is a stable-handle slab ([`super::BoxHeap`]); the sweep
    /// frees unmarked slots in place rather than compacting. Each freed
    /// slot's generation is bumped, so any outstanding `Data::*BoxRef`
    /// (in Rust locals or anywhere else GC can't reach) fails fast on
    /// dereference instead of silently aliasing the slot's next occupant.
    pub fn collect_garbage(&mut self) -> Result<(), RuntimeError> {
        if !self.profiling_enabled {
            return self.collect_garbage_inner();
        }
        let start = std::time::Instant::now();
        self.profile.gc_runs += 1;
        let result = self.collect_garbage_inner();
        self.profile.gc_ns += start.elapsed().as_nanos() as u64;
        result
    }

    fn collect_garbage_inner(&mut self) -> Result<(), RuntimeError> {
        self.flush_released_roots();
        // Mark phase: identify all reachable boxes
        let mut marked = HashSet::new();
        self.mark_reachable(&mut marked);

        // Sweep phase: free unmarked slots and run finalizers
        let result = self.sweep(&marked);
        self.collection_guards
            .retain(|guard| guard.strong_count() != 0);
        result
    }

    /// Mark phase: traverse all roots and mark reachable boxes
    fn mark_reachable(&self, marked: &mut HashSet<u32>) {
        let mut pending = Vec::new();
        for frame in &self.stack {
            pending.extend(&frame.stack);
            pending.extend(&frame.locals);
            pending.extend(&frame.params);
            for location in frame
                .local_locations
                .iter()
                .chain(frame.parameter_locations.iter())
                .flatten()
            {
                if location.runtime_id == self.instance_id()
                    && let Ok(value) = self.box_heap.get(location.owner, location.generation)
                    && marked.insert(location.owner)
                {
                    pending.push(value);
                }
            }
        }

        for vars in &self.module_vars {
            pending.extend(vars);
        }
        pending.extend(self.external_roots.iter().flatten());

        let mut structs = HashSet::new();
        while let Some(data) = pending.pop() {
            match data {
                Data::ManagedReference { location, .. } => {
                    if location.runtime_id == self.instance_id()
                        && let Ok(value) = self.box_heap.get(location.owner, location.generation)
                        && marked.insert(location.owner)
                    {
                        pending.push(value);
                    }
                }
                Data::BoxRef { idx, generation }
                | Data::ProtoBoxRef {
                    box_idx: idx,
                    generation,
                    ..
                } => {
                    if let Ok(value) = self.box_heap.get(*idx, *generation)
                        && marked.insert(*idx)
                    {
                        pending.push(value);
                    }
                }
                Data::StructRef(idx) | Data::ProtoRefRef { ref_idx: idx, .. } => {
                    if structs.insert(*idx)
                        && let Some(value) = self.heap.get(*idx as usize)
                    {
                        pending.extend(&value.fields);
                    }
                }
                Data::Array(elements) | Data::Tuple(elements) => {
                    pending.extend(elements.iter());
                }
                Data::Some(inner) => pending.push(inner),
                Data::Closure { captures, .. } => pending.extend(captures.iter()),
                Data::Map(map) => {
                    for entry in map.entries() {
                        pending.push(entry.key());
                        pending.push(entry.value());
                    }
                }
                _ => {}
            }
        }
    }

    /// Sweep phase: free unmarked slots in place. Owned `Data::Foreign`
    /// cells trigger their proto's registered finalizer host fn with
    /// type_tag and handle metadata.
    ///
    /// Slot indices are stable; freeing only bumps the generation and
    /// pushes the slot onto the free list for future allocations.
    /// References elsewhere in the graph need no rewriting.
    fn sweep(&mut self, marked: &HashSet<u32>) -> Result<(), RuntimeError> {
        let mut pending_finalizers: Vec<(String, String, i64)> = Vec::new();

        // Walk the live slots and identify those not in the mark set.
        let to_free: Vec<u32> = self
            .box_heap
            .iter_live()
            .filter_map(|(idx, _)| {
                if marked.contains(&idx) {
                    None
                } else {
                    Some(idx)
                }
            })
            .collect();

        for idx in to_free {
            // Capture finalizer metadata before freeing the slot.
            if let Some(Data::Foreign {
                type_tag,
                handle,
                owned: true,
                ..
            }) = self.box_heap.get_unchecked(idx)
                && let Some(reg) = self.foreign_types.get(type_tag.as_str())
                && let Some(name) = &reg.finalizer
            {
                pending_finalizers.push((name.clone(), type_tag.clone(), *handle));
            }
            self.box_heap.free(idx);
        }

        // Fire finalizers in collection order. Each finalizer is an
        // ordinary host fn registered via `register_host_function`; it
        // receives type_tag at the top of the stack and handle below it.
        for (name, type_tag, handle) in pending_finalizers {
            let host_fn = self.host_functions.get(&name).cloned().ok_or_else(|| {
                RuntimeError::Other(format!(
                    "Foreign finalizer '{}' for type_tag '{}' is not registered",
                    name, type_tag
                ))
            })?;
            let stack_len = {
                let frame = self.stack.last_mut().ok_or(RuntimeError::NoStackFrame)?;
                let stack_len = frame.stack.len();
                frame.stack.push(Data::Int(handle));
                frame.stack.push(Data::string(type_tag.clone()));
                stack_len
            };
            if let Err(err) = host_fn(self) {
                if let Some(frame) = self.stack.last_mut() {
                    frame.stack.truncate(stack_len);
                }
                return Err(RuntimeError::Other(format!(
                    "Foreign finalizer '{}' for type_tag '{}' failed: {}",
                    name, type_tag, err
                )));
            }
        }
        Ok(())
    }
}
