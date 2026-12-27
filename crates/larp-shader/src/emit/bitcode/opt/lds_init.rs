//! Initializes fixed LDS (`addrspace(3)`) slots at compute shader entry whenever a static
//! constant-indexed read can reach a slot without a dominating write on all paths from entry
//! (and without a covering dynamic LDS store).
//!
//! Prevents AMD RDNA GPU hangs (`DXGI_ERROR_DEVICE_HUNG`) caused by compute shaders reading
//! uninitialized groupshared memory counters/flags on inactive or skipped threads.

use std::collections::{HashMap, HashSet};

use super::super::{Attr, Module, Op, Rmw, TypeDef, V};

const MAX_SLOTS: usize = 16;
const SYNC_AND_TGSM: u32 = 9;

#[derive(Clone, Copy)]
enum Access {
    Read(u32),
    Write(u32),
    Update(u32),
}

impl Access {
    fn read(self) -> Option<u32> {
        match self {
            Self::Read(k) | Self::Update(k) => Some(k),
            Self::Write(_) => None,
        }
    }

    fn write(self) -> Option<u32> {
        match self {
            Self::Write(k) | Self::Update(k) => Some(k),
            Self::Read(_) => None,
        }
    }
}

impl Module {
    /// Zero-initializes (or `u32::MAX`-initializes for `UMin`-only slots) up to `MAX_SLOTS`
    /// constant-indexed LDS dwords at block 0 entry if any path from entry can read them before
    /// writing, and emits `dx.op.barrier(SYNC_AND_TGSM)` when the slots are shared across threads.
    pub(super) fn pass_lds_init(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let Some((global, dwords)) = self.find_i32_lds_global() else {
            return false;
        };
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut by_block: Vec<Vec<Access>> = vec![Vec::new(); n];
        let mut dyn_write_block = vec![false; n];
        let mut has_u_min: HashSet<u32> = HashSet::new();
        let mut literal_store: HashMap<u32, u32> = HashMap::new();
        let mut read_slots: HashSet<u32> = HashSet::new();
        let mut written_slots: HashSet<u32> = HashSet::new();

        for &b in &tree.order {
            for &id in &self.blocks[b].body {
                let (ptr, kind) = match self.insts[id as usize].op {
                    Op::Load(p) => (p, 0u8),
                    Op::Store(p, _) => (p, 1u8),
                    Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => (p, 2u8),
                    _ => continue,
                };
                if !self.is_lds_ptr(ptr) {
                    continue;
                }
                let Some(index) = self.lds_gep_index(ptr, global) else {
                    if kind != 0 {
                        dyn_write_block[b] = true;
                    }
                    continue;
                };
                match self.int_k(index) {
                    Some((32, k)) if k < u64::from(dwords) => {
                        let slot = k as u32;
                        let acc = match kind {
                            0 => {
                                read_slots.insert(slot);
                                Access::Read(slot)
                            }
                            1 => {
                                written_slots.insert(slot);
                                if let Op::Store(_, v) = self.insts[id as usize].op
                                    && let Some((32, lit)) = self.int_k(v)
                                {
                                    literal_store.entry(slot).or_insert(lit as u32);
                                }
                                Access::Write(slot)
                            }
                            _ => {
                                read_slots.insert(slot);
                                written_slots.insert(slot);
                                if matches!(self.insts[id as usize].op, Op::AtomicRmw(Rmw::UMin, ..)) {
                                    has_u_min.insert(slot);
                                }
                                Access::Update(slot)
                            }
                        };
                        by_block[b].push(acc);
                    }
                    Some(_) => return false,
                    None if kind != 0 => {
                        dyn_write_block[b] = true;
                    }
                    None => {}
                }
            }
        }
        if read_slots.is_empty() {
            return false;
        }

        // Propagate forward whether any dynamic LDS write may reach each block.
        let mut dyn_in = vec![false; n];
        let mut dyn_out = vec![false; n];
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &tree.order {
                let inc = tree.preds[b].iter().any(|&p| dyn_out[p]);
                let out = inc || dyn_write_block[b];
                if inc != dyn_in[b] || out != dyn_out[b] {
                    dyn_in[b] = inc;
                    dyn_out[b] = out;
                    changed = true;
                }
            }
        }

        // Standard forward must-written dataflow over the tracked read slots.
        let mut tracked: Vec<u32> = read_slots.into_iter().collect();
        tracked.sort_unstable();
        let slot_idx: HashMap<u32, usize> = tracked.iter().enumerate().map(|(i, &k)| (k, i)).collect();
        let words = tracked.len().div_ceil(64);
        let mut must_out: Vec<Option<Vec<u64>>> = vec![None; n];

        let entry_state = |b: usize, out: &[Option<Vec<u64>>]| -> Option<Vec<u64>> {
            if b == 0 {
                return Some(vec![0u64; words]);
            }
            let mut met: Option<Vec<u64>> = None;
            for p in tree.preds[b].iter().filter_map(|&p| out[p].as_ref()) {
                met = Some(match met {
                    None => p.clone(),
                    Some(m) => m.iter().zip(p).map(|(a, b)| a & b).collect(),
                });
            }
            met
        };

        let mut df_changed = true;
        while df_changed {
            df_changed = false;
            for &b in &tree.order {
                let Some(mut state) = entry_state(b, &must_out) else { continue };
                for &acc in &by_block[b] {
                    if let Some(k) = acc.write()
                        && let Some(&idx) = slot_idx.get(&k)
                    {
                        state[idx / 64] |= 1u64 << (idx % 64);
                    }
                }
                if must_out[b].as_ref() != Some(&state) {
                    must_out[b] = Some(state);
                    df_changed = true;
                }
            }
        }

        // Collect slots read without being definitely written on all paths (and without a
        // reaching dynamic LDS store).
        let mut unwritten: Vec<u32> = Vec::new();
        for &b in &tree.order {
            if dyn_in[b] || dyn_write_block[b] {
                continue;
            }
            let Some(mut state) = entry_state(b, &must_out) else { continue };
            for &acc in &by_block[b] {
                if let Some(k) = acc.read()
                    && let Some(&idx) = slot_idx.get(&k)
                    && (state[idx / 64] & (1u64 << (idx % 64))) == 0
                {
                    unwritten.push(k);
                }
                if let Some(k) = acc.write()
                    && let Some(&idx) = slot_idx.get(&k)
                {
                    state[idx / 64] |= 1u64 << (idx % 64);
                }
            }
        }
        unwritten.sort_unstable();
        unwritten.dedup();
        if unwritten.is_empty() || unwritten.len() > MAX_SLOTS {
            return false;
        }

        let shared = unwritten.iter().any(|k| written_slots.contains(k));
        let mut minima = HashMap::new();
        for &k in &unwritten {
            if has_u_min.contains(&k) {
                minima.insert(k, literal_store.get(&k).copied().unwrap_or(u32::MAX));
            }
        }
        self.init_lds_slots_at_entry(global, &unwritten, shared, &minima);
        true
    }

    fn find_i32_lds_global(&self) -> Option<(V, u32)> {
        let mut found = None;
        for (idx, g) in self.globals.iter().enumerate() {
            if g.space != 3 {
                continue;
            }
            if found.is_some() {
                return None;
            }
            if let TypeDef::Array(dwords, elem) = self.types[g.ty.0 as usize]
                && self.types[elem.0 as usize] == TypeDef::Int(32)
            {
                found = Some((V::Global(idx as u32), dwords));
            } else {
                return None;
            }
        }
        found
    }

    fn is_lds_ptr(&self, ptr: V) -> bool {
        matches!(self.types[self.type_of(ptr).0 as usize], TypeDef::Ptr(_, 3))
    }

    fn lds_gep_index(&self, ptr: V, global: V) -> Option<V> {
        let V::Inst(i) = ptr else { return None };
        let Op::Gep(_, base, ref indices) = self.insts[i as usize].op else { return None };
        if base != global || indices.len() != 2 || self.int_k(indices[0]) != Some((32, 0)) {
            return None;
        }
        Some(indices[1])
    }

    fn init_lds_slots_at_entry(&mut self, global: V, slots: &[u32], shared: bool, minima: &HashMap<u32, u32>) {
        let start = self.blocks[0].body.len();
        for &k in slots {
            let index = self.i32(k);
            let ptr = self.element(0, global, index);
            let initial = self.i32(minima.get(&k).copied().unwrap_or(0));
            self.store(0, ptr, initial);
        }
        if shared && !self.entry_barrier_leads(start) {
            let (void, i32t) = (self.void(), self.int(32));
            let ty = self.func_ty(void, vec![i32t, i32t]);
            let barrier = self.function("dx.op.barrier", ty, Some(Attr::NoDuplicate), false);
            let (op, mode) = (self.i32(80), self.i32(SYNC_AND_TGSM));
            self.call(0, barrier, vec![op, mode]);
        }
        let fresh: Vec<u32> = self.blocks[0].body.drain(start..).collect();
        self.blocks[0].body.splice(0..0, fresh);
    }

    fn entry_barrier_leads(&self, end: usize) -> bool {
        for &id in &self.blocks[0].body[..end] {
            if let Some(mode) = self.barrier_mode(id) {
                return mode & SYNC_AND_TGSM == SYNC_AND_TGSM;
            }
            if let Op::Load(p) | Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) =
                self.insts[id as usize].op
                && self.is_lds_ptr(p)
            {
                return false;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Term, pred};

    #[test]
    fn conditionally_written_lds_slot_is_zero_initialized_at_entry_with_barrier() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let arr = m.array(8, i32t);
        let lds = m.global("lds", arr, 3);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);

        let [entry, write_blk, read_blk] = [(); 3].map(|_| m.new_block());
        let (op_tid, zero, two, forty_two) = (m.i32(93), m.i32(0), m.i32(2), m.i32(42));
        let tid = m.call(entry, tid_fn, vec![op_tid, zero]);
        let is_zero = m.cmp(entry, pred::EQ, tid, zero);
        m.terminate(entry, Term::CondBr(is_zero, write_blk, read_blk));

        let p0 = m.element(write_blk, lds, two);
        m.store(write_blk, p0, forty_two);
        m.terminate(write_blk, Term::Br(read_blk));

        let p1 = m.element(read_blk, lds, two);
        let _val = m.load(read_blk, p1);
        m.terminate(read_blk, Term::Ret);

        assert!(m.pass_lds_init());
        // Entry now starts with Gep + Store(0) + barrier(SYNC_AND_TGSM), and second pass is a no-op.
        let entry_barriers = m.blocks[0]
            .body
            .iter()
            .filter(|&&id| m.barrier_mode(id) == Some(SYNC_AND_TGSM))
            .count();
        assert_eq!(entry_barriers, 1);
        assert!(!m.pass_lds_init());
    }

    #[test]
    fn definitely_written_lds_slot_is_left_alone() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let arr = m.array(4, i32t);
        let lds = m.global("lds", arr, 3);
        let entry = m.new_block();
        let (zero, seven) = (m.i32(0), m.i32(7));
        let p = m.element(entry, lds, zero);
        m.store(entry, p, seven);
        let _v = m.load(entry, p);
        m.terminate(entry, Term::Ret);

        assert!(!m.pass_lds_init());
    }
}
