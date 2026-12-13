//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value, bitcasts through `select` of free
//!   bitcasts) give their operand, `i32` block-entry PHIs strictly carrying
//!   `f32` bitcasts are retyped to `f32`, monotone guarded-demand unwraps
//!   redundant `select` guards, and empty trampolines/dead diamonds collapse
//!   in [`Module::simplify_cfg`]. Float arithmetic is left alone: `x + 0.0`
//!   and `x * 1.0` are not `x` for every `x`.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a comparison in either operand order, a register read as a float
//!   again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the canonical
//!   comparison and its opposite). The lowering branches on a lane's
//!   condition and then guards each instruction behind the branch with the
//!   same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. A read whose first place is inside a branch or a loop
//!   stays there. Not by the view's kind alone: a program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//!
//! Which passes run is `emit::shader_opt()` (`LARP_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

mod guarded_facts;

use super::{
    Attr, Bin, Cast, Const, Func, FxHashMap, FxHasher, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::shader::{CONSTANTS_REACH, ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// Intra-block Wave32 dead / redundant `dx.op.barrier` elimination
/// (`LARP_W32_BARRIER_OPT`): drops covered adjacent barriers, read-after-read
/// TGSM-only `barrier(9)` between LDS loads, and dead trailing TGSM-only
/// `barrier(9)` before `Term::Ret`.
pub const BARRIERS: u32 = 128;
/// The passes over the module.
pub const MODULE: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIXED;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST;

/// [`Module::heap_index_kinds`]: the index of a heap handle that is not marked non-uniform.
const UNIFORM_INDEX: u8 = 1;
/// [`Module::heap_index_kinds`]: the index of a heap handle marked non-uniform.
const NON_UNIFORM_INDEX: u8 = 2;

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A native DXIL `half` (`f16`) operand or result.
    pub native_low_precision: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
}

const EMPTY_SLOT: u32 = u32::MAX;

/// Result of looking up (and inserting on miss) an instruction in [`InstSet`].
#[derive(Debug)]
enum Lookup {
    /// Identical earlier instruction already present in the set.
    Hit(V),
    /// Newly inserted with this hash (pass `(hash, inst_idx)` to [`InstSet::remove`]).
    Inserted(u64),
    /// Instruction kind is not value-numbered (Phi, Store, AtomicRmw, CmpXchg).
    Unkeyable,
}

/// Open-addressed hash set of instruction indices (`u32`) keyed by structural
/// value-numbering equality over `insts` and `types`, with backward-shift
/// deletion (zero tombstones, zero `Key`/`Vec<V>` heap allocations).
#[derive(Default)]
struct InstSet {
    slots: Vec<(u64, u32)>,
    len: usize,
}

#[inline]
fn inst_key_hash(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<u64> {
    let inst = &insts[i as usize];
    let mut h = FxHasher::default();
    match &inst.op {
        Op::Bin(op, a, b) => {
            // Integer sums, products and bit operations whichever way round;
            // float ones as written (which NaN an operation of two NaNs gives
            // is the hardware's choice by operand).
            let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            h.add(0);
            h.add(u64::from(*op as u8));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Cast(op, v) => {
            h.add(1);
            h.add(u64::from(*op as u8));
            h.add(u64::from(inst.ty.0));
            v.hash(&mut h);
        }
        Op::Cmp(p, a, b) => {
            let (p, a, b) = canonical_cmp(*p, *a, *b);
            h.add(2);
            h.add(u64::from(p));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Select(c, t, f) => {
            h.add(3);
            c.hash(&mut h);
            t.hash(&mut h);
            f.hash(&mut h);
        }
        Op::Extract(a, n) => {
            h.add(4);
            a.hash(&mut h);
            h.add(u64::from(*n));
        }
        Op::Call(f, args) => {
            h.add(5);
            h.add(u64::from(*f));
            h.add(args.len() as u64);
            for a in args {
                a.hash(&mut h);
            }
        }
        Op::Gep(ty, p, idx) => {
            h.add(6);
            h.add(u64::from(ty.0));
            p.hash(&mut h);
            h.add(idx.len() as u64);
            for x in idx {
                x.hash(&mut h);
            }
        }
        Op::Load(p) => {
            h.add(7);
            p.hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

#[inline]
fn inst_key_eq(insts: &[Inst], types: &[TypeDef], a_idx: u32, b_idx: u32) -> bool {
    let ia = &insts[a_idx as usize];
    let ib = &insts[b_idx as usize];
    match (&ia.op, &ib.op) {
        (Op::Bin(op1, x1, y1), Op::Bin(op2, x2, y2)) => {
            if op1 != op2 {
                return false;
            }
            let c1 = matches!(op1, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ia.ty.0 as usize], TypeDef::Int(_));
            let c2 = matches!(op2, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ib.ty.0 as usize], TypeDef::Int(_));
            let (x1, y1) = if c1 && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if c2 && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Cast(op1, v1), Op::Cast(op2, v2)) => op1 == op2 && ia.ty == ib.ty && v1 == v2,
        (Op::Cmp(p1, x1, y1), Op::Cmp(p2, x2, y2)) => {
            canonical_cmp(*p1, *x1, *y1) == canonical_cmp(*p2, *x2, *y2)
        }
        (Op::Select(c1, t1, f1), Op::Select(c2, t2, f2)) => c1 == c2 && t1 == t2 && f1 == f2,
        (Op::Extract(x1, n1), Op::Extract(x2, n2)) => x1 == x2 && n1 == n2,
        (Op::Call(f1, args1), Op::Call(f2, args2)) => f1 == f2 && args1 == args2,
        (Op::Gep(ty1, p1, idx1), Op::Gep(ty2, p2, idx2)) => {
            ty1 == ty2 && p1 == p2 && idx1 == idx2
        }
        (Op::Load(p1), Op::Load(p2)) => p1 == p2,
        _ => false,
    }
}

impl InstSet {
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mask = new_cap - 1;
        let mut next = vec![(0u64, EMPTY_SLOT); new_cap];
        for &(h, cur) in &self.slots {
            if cur == EMPTY_SLOT {
                continue;
            }
            let mut idx = (h as usize) & mask;
            while next[idx].1 != EMPTY_SLOT {
                idx = (idx + 1) & mask;
            }
            next[idx] = (h, cur);
        }
        self.slots = next;
    }

    fn get_or_insert(&mut self, insts: &[Inst], types: &[TypeDef], i: u32) -> Lookup {
        let Some(hash) = inst_key_hash(insts, types, i) else {
            return Lookup::Unkeyable;
        };
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut idx = (hash as usize) & mask;
            loop {
                let (h, cur) = self.slots[idx];
                if cur == EMPTY_SLOT {
                    if (self.len + 1) * 10 < self.slots.len() * 7 {
                        self.slots[idx] = (hash, i);
                        self.len += 1;
                        return Lookup::Inserted(hash);
                    }
                    break;
                }
                if h == hash && inst_key_eq(insts, types, cur, i) {
                    return Lookup::Hit(V::Inst(cur));
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].1 != EMPTY_SLOT {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (hash, i);
        self.len += 1;
        Lookup::Inserted(hash)
    }

    fn remove(&mut self, hash: u64, i: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let cur = self.slots[idx].1;
            debug_assert_ne!(cur, EMPTY_SLOT, "InstSet::remove of absent entry");
            if cur == EMPTY_SLOT {
                return;
            }
            if cur == i {
                break;
            }
            idx = (idx + 1) & mask;
        }
        let mut hole = idx;
        let mut next = (hole + 1) & mask;
        loop {
            let (h, cur) = self.slots[next];
            if cur == EMPTY_SLOT {
                break;
            }
            let ideal = (h as usize) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            let dist_next = next.wrapping_sub(ideal) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = (h, cur);
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = (0, EMPTY_SLOT);
        self.len -= 1;
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill((0, EMPTY_SLOT));
            self.len = 0;
        }
    }
}

/// Precomputed per-function flags for [`Module::merge`]'s [`FIXED`] pass so
/// instruction loops compare integer IDs instead of matching `dx.op.` strings.
struct FixedFuncs {
    buf_load: Vec<bool>,
    annotate: Option<u32>,
    binding: Option<u32>,
}

/// Precomputed per-function category for [`Module::usage`].
#[derive(Clone, Copy)]
enum UsageCall {
    Other,
    Wave,
    Heap,
    Atomic64,
    TypedLoad,
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
    /// Immediate dominator per block (`usize::MAX` for unreachable blocks).
    idom: Vec<usize>,
}

/// Whether native Windows D3D12 hardware descriptor-heap bounds checking can
/// replace redundant `UMin(off, 0x7FFF_FFC0 / 0x07FF_FFFF)` clamps on proven
/// safe heap-descriptor accesses (`LARP_NATIVE_HEAP_BOUNDS`, default ON on
/// Windows, OFF on non-Windows/vkd3d-proton).
pub(crate) fn native_heap_bounds_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| match std::env::var("LARP_NATIVE_HEAP_BOUNDS") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
        Err(_) => cfg!(windows),
    })
}

fn dom_lca(idom: &[usize], depth: &[usize], mut a: usize, mut b: usize) -> usize {
    while depth[a] > depth[b] {
        a = idom[a];
    }
    while depth[b] > depth[a] {
        b = idom[b];
    }
    while a != b {
        a = idom[a];
        b = idom[b];
    }
    a
}

fn dominates(idom: &[usize], a: usize, b: usize) -> bool {
    if a >= idom.len() || b >= idom.len() || idom[a] == usize::MAX || idom[b] == usize::MAX {
        return false;
    }
    let mut cur = b;
    loop {
        if cur == a {
            return true;
        }
        if cur == 0 {
            return false;
        }
        cur = idom[cur];
    }
}

/// Canonical `(pred, a, b)` for comparison equivalence: symmetric predicates
/// order operands `a <= b`, and greater-than predicates flip to less-than by
/// swapping `(a, b)`. Preserves IEEE-754 NaN semantics for every float
/// predicate (ordered stays ordered, unordered stays unordered).
fn canonical_cmp(p: u8, a: V, b: V) -> (u8, V, V) {
    match p {
        pred::EQ
        | pred::NE
        | pred::OEQ
        | pred::UEQ
        | pred::ONE
        | pred::UNE
        | pred::ORD
        | pred::UNO => {
            if b < a {
                (p, b, a)
            } else {
                (p, a, b)
            }
        }
        pred::IUGT => (pred::IULT, b, a),
        pred::IUGE => (pred::IULE, b, a),
        pred::SGT => (pred::SLT, b, a),
        pred::SGE => (pred::SLE, b, a),
        pred::OGT => (pred::OLT, b, a),
        pred::OGE => (pred::OLE, b, a),
        pred::UGT => (pred::ULT, b, a),
        pred::UGE => (pred::ULE, b, a),
        _ => (p, a, b),
    }
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// What holds in the block being walked: values that are a known bit there
/// (direct-indexed by instruction ID: `0 = unknown, 1 = false, 2 = true`), and
/// comparisons (by their operands) with a known outcome, backed by flat undo
/// stacks to avoid per-block heap allocations during the dominator-tree walk.
struct Facts {
    bits: Vec<u8>,
    bits_undo: Vec<u32>,
    compares: FxHashMap<(u8, V, V), bool>,
    compares_undo: Vec<(u8, V, V)>,
}

impl Facts {
    fn new(num_insts: usize) -> Self {
        Self {
            bits: vec![0; num_insts],
            bits_undo: Vec::new(),
            compares: FxHashMap::default(),
            compares_undo: Vec::new(),
        }
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

/// Root address space of a pointer operand traced through `Op::Gep` chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PtrRoot {
    /// Initialized constant table global (immutable).
    ConstGlobal,
    /// Thread-group shared memory global (`space == 3`, LDS/TGSM).
    SharedGlobal,
    /// Any other pointer (conservative).
    Unknown,
}

/// Intra-block `dx.op.barrier(mode)` state machine for [`BARRIERS`]:
/// 1. Adjacent covered barrier: `B1(m1) -> [Effect::Pure*] -> B2(m2)` with
///    `(m2 & m1) == m2` drops `B2`.
/// 2. Read-after-read TGSM-only middle barrier:
///    `B_anchor(m & 9 == 9) -> [>=1 LDS load] -> B_mid(9) -> [>=1 LDS load] -> B_end(m & 9 == 9) | Ret`
///    (with only pure ops, proven read-only SRV loads, or lane ops in between) drops `B_mid`.
/// 3. Dead trailing TGSM-only barrier before `Term::Ret`:
///    `B_tail(mode)` with `(mode & 1) != 0 && (mode & !(1 | 8)) == 0` (explicitly
///    excluding UAV/device fence bits `2 | 4` and fence-only `mode == 8`) followed
///    only by pure ops / const-table loads / proven read-only SRV reads / non-LDS
///    non-atomic sink stores and ending in `Term::Ret` drops `B_tail`.
#[derive(Default)]
struct BarrierState {
    adj: Option<u64>,
    rar: RarState,
    dead_tail: Option<usize>,
}

#[derive(Default, Clone, Copy)]
enum RarState {
    #[default]
    None,
    AfterAnchor {
        anchor_mode: u64,
        saw_lds_load: bool,
    },
    AfterMid {
        anchor_mode: u64,
        mid_mode: u64,
        mid_pos: usize,
        saw_lds_load: bool,
    },
    TailBeforeRet {
        mid_pos: usize,
    },
}

impl BarrierState {
    fn reset(&mut self) {
        self.adj = None;
        self.rar = RarState::None;
        self.dead_tail = None;
    }

    fn is_group_tgsm_only(mode: u64) -> bool {
        (mode & 1) != 0 && (mode & !(1 | 8)) == 0
    }

    fn on_load(&mut self, root: PtrRoot) {
        self.adj = None;
        match root {
            PtrRoot::ConstGlobal => {}
            PtrRoot::SharedGlobal => {
                self.dead_tail = None;
                match &mut self.rar {
                    RarState::AfterAnchor { saw_lds_load, .. }
                    | RarState::AfterMid { saw_lds_load, .. } => *saw_lds_load = true,
                    RarState::TailBeforeRet { .. } | RarState::None => {}
                }
            }
            PtrRoot::Unknown => self.reset(),
        }
    }

    fn on_readonly_srv_read(&mut self) {
        self.adj = None;
        self.rar = match self.rar {
            RarState::AfterAnchor { anchor_mode, saw_lds_load } => {
                RarState::AfterAnchor { anchor_mode, saw_lds_load }
            }
            RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
                if mid_mode & (2 | 4) == 0 =>
            {
                RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }

    fn on_lanes(&mut self) {
        self.adj = None;
        self.rar = match self.rar {
            RarState::AfterAnchor { anchor_mode, saw_lds_load } => {
                RarState::AfterAnchor { anchor_mode, saw_lds_load }
            }
            RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
                if Self::is_group_tgsm_only(mid_mode) =>
            {
                RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }

    fn on_non_lds_sink_store(&mut self) {
        self.adj = None;
        self.rar = match self.rar {
            RarState::AfterMid { mid_mode, mid_pos, saw_lds_load: true, .. }
                if Self::is_group_tgsm_only(mid_mode) =>
            {
                RarState::TailBeforeRet { mid_pos }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one).
    pub(crate) fn optimise(&mut self, passes: u32) {
        if passes & (FOLD | REUSE | FACTS | LOADS | FIXED | BARRIERS) != 0 {
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            for _ in 0..6 {
                let mut changed = self.merge(passes);
                if passes & FACTS != 0 && crate::emit::lower::host_is_amd() {
                    changed |= self.thread();
                }
                if passes & FOLD != 0 {
                    changed |= self.retype_float_phis();
                    changed |= self.simplify_guarded_uses();
                    changed |= self.fold_select_trees();
                    changed |= self.prune();
                    changed |= self.branch_on_plain_conditions();
                    if passes & DEAD != 0 {
                        // Drop dead ALU and unread phis first so dead diamonds
                        // become empty trampolines for `simplify_cfg`.
                        self.drop_dead_insts();
                    }
                    changed |= self.simplify_cfg();
                }
                if !changed {
                    break;
                }
            }
            // Phase 3: Whole-CFG LCA hoisting of repeated immutable host table
            // reads (`t252`/`t254`/`t255`) + downstream handle/shift decode chains,
            // and zero-speculation loop-header LICM.
            let mut hoisted = false;
            if passes & (FIXED | REUSE) == (FIXED | REUSE) {
                hoisted |= self.hoist_table_reads_to_lca();
            }
            if passes & (REUSE | FOLD) == (REUSE | FOLD) {
                for _ in 0..2 {
                    if !self.hoist_loop_header_invariants() {
                        break;
                    }
                    hoisted = true;
                }
            }
            if hoisted {
                for _ in 0..2 {
                    let mut changed = self.merge(passes);
                    if passes & FOLD != 0 {
                        changed |= self.prune();
                        changed |= self.branch_on_plain_conditions();
                        if passes & DEAD != 0 {
                            self.drop_dead_insts();
                        }
                        changed |= self.simplify_cfg();
                    }
                    if !changed {
                        break;
                    }
                }
            }
            if passes & LOADS != 0 && self.coalesce_raw_loads() {
                // Clean up dead address/clamp/shifted ops and CSE extracted channels.
                self.merge(passes);
            }
            // Strip redundant `UMin(off, 0x7FFF_FFC0 / 0x07FF_FFFF)` clamps on
            // hardware-bounds-checked descriptor-heap accesses (Windows D3D12).
            if passes & FOLD != 0 && native_heap_bounds_enabled() && self.strip_redundant_bounds_clamps() {
                self.merge(passes);
            }
            // Upgrade `rawBufferLoad` alignment hints from 4 -> 8/16 when final
            // byte offset is provably 8/16-byte aligned.
            if passes & LOADS != 0 {
                self.upgrade_raw_load_alignments();
            }
        }
        if passes & DEAD != 0 {
            self.drop_dead();
        }
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
            idom,
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, repl: &[Option<V>], v: V, holds: bool, facts: &mut Facts, depth: u32) {
        let v = resolve(repl, v);
        let V::Inst(i) = v else { return };
        if facts.bits[i as usize] != 0 {
            return;
        }
        facts.bits[i as usize] = if holds { 2 } else { 1 };
        facts.bits_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(repl, a, true, facts, depth - 1);
                self.learn(repl, b, true, facts, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(repl, a, false, facts, depth - 1);
                self.learn(repl, b, false, facts, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (a, b) = (resolve(repl, a), resolve(repl, b));
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(repl, x, holds != (k != 0), facts, depth - 1);
            }
            // Boolean selects used by exec-mask updates (`select c, t, true` / `select c, false, f`).
            Op::Select(c, t, f) => {
                let (c, t, f) = (resolve(repl, c), resolve(repl, t), resolve(repl, f));
                let kt = self.int_k(t).map(|(_, k)| k != 0);
                let kf = self.int_k(f).map(|(_, k)| k != 0);
                match (holds, kt, kf) {
                    (false, _, Some(true)) => {
                        self.learn(repl, c, true, facts, depth - 1);
                        self.learn(repl, t, false, facts, depth - 1);
                    }
                    (true, Some(false), _) => {
                        self.learn(repl, c, false, facts, depth - 1);
                        self.learn(repl, f, true, facts, depth - 1);
                    }
                    (false, Some(true), _) => {
                        self.learn(repl, c, false, facts, depth - 1);
                        self.learn(repl, f, false, facts, depth - 1);
                    }
                    (true, _, Some(false)) => {
                        self.learn(repl, c, true, facts, depth - 1);
                        self.learn(repl, t, true, facts, depth - 1);
                    }
                    _ => {}
                }
            }
            // The comparison itself and its opposite, both canonicalised so
            // flipped operands (`b > a` vs `a < b`) hit the same entry.
            Op::Cmp(p, a, b) => {
                let (a, b) = (resolve(repl, a), resolve(repl, b));
                for (key, val) in [
                    (canonical_cmp(p, a, b), holds),
                    (canonical_cmp(opposite(p), a, b), !holds),
                ] {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        facts.compares.entry(key)
                    {
                        e.insert(val);
                        facts.compares_undo.push(key);
                    }
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types.get(ty.0 as usize)? {
            TypeDef::Int(bits) => Some(*bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = self.consts.get(i as usize)? else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    #[cfg(test)]
    pub(crate) fn bin_const_count(&self, target: Bin, rhs: u64) -> usize {
        self.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| {
                matches!(
                    self.insts[i as usize].op,
                    Op::Bin(op, _, k) if op == target && self.int_k(k).is_some_and(|(_, v)| v == rhs)
                )
            })
            .count()
    }

    /// Returns `(entry_lshr5_for_base, load_offsets)` for a hoisted entry-block
    /// `base_byte = (user_data >> 5) << 2` in the post-optimisation IR:
    /// - `entry_lshr5_for_base`: `1` iff the entry block retains `base_byte = Shl(slot, 2)`
    ///   fed directly by `slot = LShr(_, 5)` in the entry block.
    /// - `load_offsets`: sorted, deduplicated constant byte offsets `k` observed on
    ///   actual `dx.op.rawBufferLoad.*` calls reading `table_handle` (`t<SLOT_TABLES>`)
    ///   whose byte-offset operand (unwrapping `Shader::op`'s `UMin(..., 0x7fff_ffc0)`
    ///   bounds clamp) is `base_byte` (`k = 0`) or `Add(base_byte, k)`.
    #[cfg(test)]
    pub(crate) fn entry_table_base_stats(
        &self,
        base_byte: V,
        table_handle: Option<V>,
    ) -> (usize, Vec<u32>) {
        let V::Inst(base_id) = base_byte else {
            return (0, Vec::new());
        };
        let entry = &self.blocks[0].body;
        let entry_lshr5 = if entry.contains(&base_id)
            && let Op::Bin(Bin::Shl, V::Inst(slot_id), k2) = self.insts[base_id as usize].op
            && self.int_k(k2).is_some_and(|(_, v)| v == 2)
            && entry.contains(&slot_id)
            && let Op::Bin(Bin::LShr, _, k5) = self.insts[slot_id as usize].op
            && self.int_k(k5).is_some_and(|(_, v)| v == 5)
        {
            1
        } else {
            0
        };
        let Some(handle) = table_handle else {
            return (entry_lshr5, Vec::new());
        };
        let mut offsets: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter_map(|&i| {
                let Op::Call(f, args) = &self.insts[i as usize].op else {
                    return None;
                };
                if !self.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.rawBufferLoad")
                    || args.get(1) != Some(&handle)
                {
                    return None;
                }
                let mut byte_arg = *args.get(2)?;
                // `Shader::op` wraps `rawBufferLoad` byte offsets in
                // `dx.op.binary.i32(40 /* UMin */, byte, 0x7fff_ffc0)`.
                if let V::Inst(clamp_id) = byte_arg
                    && let Op::Call(cf, cargs) = &self.insts[clamp_id as usize].op
                    && self.funcs[*cf as usize].name == "dx.op.binary.i32"
                    && cargs.len() == 3
                    && self.int_k(cargs[0]).is_some_and(|(_, op)| op == 40)
                    && self.int_k(cargs[2]).is_some_and(|(_, m)| m == 0x7fff_ffc0)
                {
                    byte_arg = cargs[1];
                }
                if byte_arg == base_byte {
                    return Some(0);
                }
                let V::Inst(add_id) = byte_arg else {
                    return None;
                };
                match self.insts[add_id as usize].op {
                    Op::Bin(Bin::Add, a, b) if a == base_byte => {
                        self.int_k(b).map(|(_, v)| v as u32)
                    }
                    Op::Bin(Bin::Add, a, b) if b == base_byte => {
                        self.int_k(a).map(|(_, v)| v as u32)
                    }
                    _ => None,
                }
            })
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        (entry_lshr5, offsets)
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::And, _, Some(m)) if bits == 32 && m == (!3u64 & all) && self.known_zero_low_bits(a, 6) >= 2 => Some(a),
                    (Bin::And, Some(m), _) if bits == 32 && m == (!3u64 & all) && self.known_zero_low_bits(b, 6) >= 2 => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    _ => {
                        // `lshr(shl(x, k), k) -> and(x, (1 << (32 - k)) - 1)` for 32-bit unsigned extracts.
                        if op == Bin::LShr
                            && bits == 32
                            && let Some(sh) = kb
                            && (1..32).contains(&sh)
                            && let V::Inst(lid) = a
                            && let Op::Bin(Bin::Shl, x, sh2) = self.insts[lid as usize].op
                            && self.int_k(sh2).is_some_and(|(_, s)| s == sh)
                        {
                            let mask_val = u64::from(u32::MAX >> (sh as u32));
                            let km = self.k(ty, bits, mask_val);
                            self.insts[i as usize].op = Op::Bin(Bin::And, x, km);
                            *changed = true;
                            return None;
                        }
                        // `and(x, not(x)) -> 0`, `or(x, not(x)) -> all` on i1.
                        if bits == 1 && matches!(op, Bin::And | Bin::Or) {
                            let is_not = |m: &Self, v: V, target: V| -> bool {
                                if let V::Inst(nid) = v
                                    && let Op::Bin(Bin::Xor, x, y) = m.insts[nid as usize].op
                                {
                                    (x == target && m.int_k(y).is_some_and(|(_, k)| k == 1))
                                        || (y == target && m.int_k(x).is_some_and(|(_, k)| k == 1))
                                } else {
                                    false
                                }
                            };
                            if is_not(self, a, b) || is_not(self, b, a) {
                                return Some(self.bool(op == Bin::Or));
                            }
                        }
                        // Wrapping 32-bit `(x + c1) + c2 -> x + (c1 + c2)`.
                        if op == Bin::Add && bits == 32 {
                            for (lhs, rhs_k) in [(a, kb), (b, ka)] {
                                if let Some(c2) = rhs_k
                                    && let V::Inst(lid) = lhs
                                    && let Op::Bin(Bin::Add, x, y) = self.insts[lid as usize].op
                                {
                                    let nested = if let Some((_, c1)) = self.int_k(y) {
                                        Some((x, c1))
                                    } else if let Some((_, c1)) = self.int_k(x) {
                                        Some((y, c1))
                                    } else {
                                        None
                                    };
                                    if let Some((base, c1)) = nested {
                                        let sum = c1.wrapping_add(c2) & all;
                                        if sum == 0 {
                                            return Some(base);
                                        }
                                        let kc = self.k(ty, bits, sum);
                                        self.insts[i as usize].op = Op::Bin(Bin::Add, base, kc);
                                        *changed = true;
                                        return None;
                                    }
                                }
                            }
                        }
                        None
                    }
                }
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                // Unsigned wrap-check elimination: `icmp ult (x + y), y` (or `iugt y, (x + y)`)
                // is identically `false` whenever `max_u32(x) + max_u32(y) <= u32::MAX`
                // (including host `SLOT_TABLES` view shifts bounded by `CONSTANTS_REACH`).
                if matches!(p, pred::IULT | pred::IUGT) {
                    let (sum_v, rhs_v) = if p == pred::IULT { (a, b) } else { (b, a) };
                    if let V::Inst(sid) = sum_v
                        && let Op::Bin(Bin::Add, x, y) = self.insts[sid as usize].op
                    {
                        let other = if x == rhs_v {
                            Some(y)
                        } else if y == rhs_v {
                            Some(x)
                        } else {
                            None
                        };
                        if let Some(other) = other {
                            let mo = u64::from(self.max_u32(other, 6));
                            let mr = if self.is_table_shift(rhs_v) {
                                CONSTANTS_REACH
                            } else {
                                u64::from(self.max_u32(rhs_v, 6))
                            };
                            if mo + mr <= u64::from(u32::MAX) {
                                return Some(self.bool(false));
                            }
                        }
                    }
                }
                // Comparing a select between two distinct integer constants against a
                // constant collapses directly to the condition, its negation, or a bool.
                if matches!(p, pred::EQ | pred::NE) {
                    let (sel_v, k_v) = if self.int_k(b).is_some() { (a, b) } else { (b, a) };
                    if let Some((_, k)) = self.int_k(k_v)
                        && let V::Inst(sid) = sel_v
                        && let Op::Select(c, t, f) = self.insts[sid as usize].op
                        && let (Some((_, kt)), Some((_, kf))) = (self.int_k(t), self.int_k(f))
                        && kt != kf
                    {
                        let t_match = (p == pred::EQ) == (k == kt);
                        let f_match = (p == pred::EQ) == (k == kf);
                        match (t_match, f_match) {
                            (true, true) => return Some(self.bool(true)),
                            (false, false) => return Some(self.bool(false)),
                            (true, false) => return Some(c),
                            (false, true) => {
                                let one = self.bool(true);
                                self.insts[i as usize].op = Op::Bin(Bin::Xor, c, one);
                                *changed = true;
                                return None;
                            }
                        }
                    }
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                None
            }
            Op::Select(mut c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                // `select (xor c, true), t, f -> select c, f, t`: eliminates negated
                // condition selects and lets nested selects + i1 canonicalization fire.
                let mut inner = false;
                if let V::Inst(cid) = c
                    && let Op::Bin(Bin::Xor, x, y) = self.insts[cid as usize].op
                {
                    if self.int_k(y).is_some_and(|(b, k)| b == 1 && k == 1) {
                        c = x;
                        std::mem::swap(&mut t, &mut f);
                        inner = true;
                    } else if self.int_k(x).is_some_and(|(b, k)| b == 1 && k == 1) {
                        c = y;
                        std::mem::swap(&mut t, &mut f);
                        inner = true;
                    }
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1) {
                    let kt = self.int_k(t).map(|k| k.1 != 0);
                    let kf = self.int_k(f).map(|k| k.1 != 0);
                    match (kt, kf) {
                        (Some(true), Some(false)) => return Some(c),
                        (Some(false), Some(true)) => {
                            let one = self.bool(true);
                            self.insts[i as usize].op = Op::Bin(Bin::Xor, c, one);
                            *changed = true;
                            return None;
                        }
                        (_, Some(false)) => {
                            self.insts[i as usize].op = Op::Bin(Bin::And, c, t);
                            *changed = true;
                            return None;
                        }
                        (Some(true), _) => {
                            self.insts[i as usize].op = Op::Bin(Bin::Or, c, f);
                            *changed = true;
                            return None;
                        }
                        _ => {}
                    }
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        if let V::Inst(s) = x
                            && let Op::Select(c, a, b) = self.insts[s as usize].op
                            && let Some(a2) = self.free_bitcast(a, from, ty)
                            && let Some(b2) = self.free_bitcast(b, from, ty)
                        {
                            self.insts[i as usize].op = Op::Select(c, a2, b2);
                            *changed = true;
                            return None;
                        }
                        self.const_bitcast(x, from, ty)
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Call(f, ref args)
                if args.len() == 3
                    && self.funcs[f as usize].name == "dx.op.binary.i32"
                    && self.int_k(args[0]).is_some_and(|(_, op)| op == 40) =>
            {
                let (a, b) = (args[1], args[2]);
                if a == b {
                    return Some(a);
                }
                let ka = self.int_k(a).map(|(_, v)| v as u32);
                let kb = self.int_k(b).map(|(_, v)| v as u32);
                if let (Some(x), Some(y)) = (ka, kb) {
                    return Some(self.i32(x.min(y)));
                }
                if let Some(y) = kb
                    && self.max_u32(a, 6) <= y
                {
                    return Some(a);
                }
                if let Some(x) = ka
                    && self.max_u32(b, 6) <= x
                {
                    return Some(b);
                }
                None
            }
            _ => None,
        }
    }

    /// Lower bound on the number of guaranteed-zero trailing bits of `v` (up to 32).
    fn known_zero_low_bits(&self, v: V, depth: u32) -> u32 {
        if let Some((_, k)) = self.int_k(v) {
            return (k as u32).trailing_zeros();
        }
        if depth == 0 {
            return 0;
        }
        let V::Inst(id) = v else { return 0 };
        match &self.insts[id as usize].op {
            Op::Bin(Bin::Shl, a, s) => {
                if let Some((_, sh)) = self.int_k(*s)
                    && sh < 32
                {
                    (self.known_zero_low_bits(*a, depth - 1) + sh as u32).min(32)
                } else {
                    0
                }
            }
            Op::Bin(Bin::Mul, a, b) => (self.known_zero_low_bits(*a, depth - 1)
                + self.known_zero_low_bits(*b, depth - 1))
            .min(32),
            Op::Bin(Bin::And, a, b) => self
                .known_zero_low_bits(*a, depth - 1)
                .max(self.known_zero_low_bits(*b, depth - 1)),
            Op::Bin(Bin::Or | Bin::Xor | Bin::Add | Bin::Sub, a, b) => self
                .known_zero_low_bits(*a, depth - 1)
                .min(self.known_zero_low_bits(*b, depth - 1)),
            Op::Select(_, t, f) => self
                .known_zero_low_bits(*t, depth - 1)
                .min(self.known_zero_low_bits(*f, depth - 1)),
            Op::Call(f, args)
                if args.len() == 3
                    && self.funcs[*f as usize].name == "dx.op.binary.i32"
                    && self.int_k(args[0]).is_some_and(|(_, op)| op == 40) =>
            {
                self.known_zero_low_bits(args[1], depth - 1)
                    .min(self.known_zero_low_bits(args[2], depth - 1))
            }
            _ => 0,
        }
    }

    /// Sound upper bound on the unsigned 32-bit value of `v`.
    fn max_u32(&self, v: V, depth: u32) -> u32 {
        if let Some((_, k)) = self.int_k(v) {
            return k as u32;
        }
        if depth == 0 {
            return u32::MAX;
        }
        let V::Inst(id) = v else { return u32::MAX };
        match &self.insts[id as usize].op {
            Op::Bin(Bin::And, a, b) => self.max_u32(*a, depth - 1).min(self.max_u32(*b, depth - 1)),
            Op::Bin(Bin::Add, a, b) => {
                let sum = u64::from(self.max_u32(*a, depth - 1))
                    + u64::from(self.max_u32(*b, depth - 1));
                if sum <= u64::from(u32::MAX) {
                    sum as u32
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Or, a, b) => {
                let m = self.max_u32(*a, depth - 1) | self.max_u32(*b, depth - 1);
                if m == 0 {
                    0
                } else {
                    u32::MAX >> m.leading_zeros()
                }
            }
            Op::Bin(Bin::Mul, a, b) => {
                let prod = u64::from(self.max_u32(*a, depth - 1))
                    * u64::from(self.max_u32(*b, depth - 1));
                if prod <= u64::from(u32::MAX) {
                    prod as u32
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::UDiv, a, b) => {
                if let Some((_, d)) = self.int_k(*b)
                    && d != 0
                {
                    self.max_u32(*a, depth - 1) / (d as u32)
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::URem, a, b) => {
                if let Some((_, d)) = self.int_k(*b)
                    && d != 0
                {
                    self.max_u32(*a, depth - 1).min((d as u32) - 1)
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::LShr, a, s) => {
                if let Some((_, sh)) = self.int_k(*s)
                    && sh < 32
                {
                    self.max_u32(*a, depth - 1) >> (sh as u32)
                } else {
                    u32::MAX
                }
            }
            Op::Bin(Bin::Shl, a, s) => {
                if let Some((_, sh)) = self.int_k(*s)
                    && sh < 32
                {
                    let m = u64::from(self.max_u32(*a, depth - 1)) << (sh as u32);
                    m.min(u64::from(u32::MAX)) as u32
                } else {
                    u32::MAX
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let from_bits = self.int_bits(self.type_of(*x)).unwrap_or(32);
                if from_bits >= 32 {
                    self.max_u32(*x, depth - 1)
                } else {
                    let cap = (1u32 << from_bits) - 1;
                    self.max_u32(*x, depth - 1).min(cap)
                }
            }
            Op::Select(_, t, f) => self.max_u32(*t, depth - 1).max(self.max_u32(*f, depth - 1)),
            Op::Call(f, args)
                if args.len() == 3
                    && self.funcs[*f as usize].name == "dx.op.binary.i32"
                    && self.int_k(args[0]).is_some_and(|(_, op)| op == 40) =>
            {
                self.max_u32(args[1], depth - 1).min(self.max_u32(args[2], depth - 1))
            }
            _ => u32::MAX,
        }
    }

    /// Whether `v` is a host `SLOT_TABLES` (`t252`) view byte-shift expression
    /// (`select(in_heap, shl(word, 4), (word >> 26) & 12)` or `shl(word, 4)`
    /// from `t252`), which by host contract (`HostHeap::heap_view`) never
    /// exceeds [`CONSTANTS_REACH`] (`0x7FFF_0000`).
    fn is_table_shift(&self, v: V) -> bool {
        let is_t252_word = |w: V| -> bool {
            let mut cur = w;
            if let V::Inst(id) = cur
                && let Op::Cast(Cast::Bitcast, inner) = self.insts[id as usize].op
            {
                cur = inner;
            }
            if let V::Inst(id) = cur
                && let Op::Extract(src, 0) = self.insts[id as usize].op
            {
                cur = src;
            }
            let V::Inst(load_id) = cur else { return false };
            let Op::Call(f, args) = &self.insts[load_id as usize].op else {
                return false;
            };
            if !self.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad.") {
                return false;
            }
            let Some(&V::Inst(ann_id)) = args.get(1) else {
                return false;
            };
            let Op::Call(af, aargs) = &self.insts[ann_id as usize].op else {
                return false;
            };
            if self.funcs[*af as usize].name != "dx.op.annotateHandle" {
                return false;
            }
            let Some(&V::Inst(bind_id)) = aargs.get(1) else {
                return false;
            };
            let Op::Call(bf, bargs) = &self.insts[bind_id as usize].op else {
                return false;
            };
            if self.funcs[*bf as usize].name != "dx.op.createHandleFromBinding" {
                return false;
            }
            let Some(&V::Const(bind)) = bargs.get(1) else {
                return false;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return false;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            field(0) == Some(u64::from(SLOT_TABLES))
                && field(2) == Some(u64::from(ROOT_CBV_SPACE))
                && field(3) == Some(0)
        };
        let is_in_heap_shl4 = |x: V| -> bool {
            if let V::Inst(id) = x
                && let Op::Bin(Bin::Shl, w, sh) = self.insts[id as usize].op
                && self.int_k(sh).is_some_and(|(_, s)| s == 4)
            {
                is_t252_word(w)
            } else {
                false
            }
        };
        if is_in_heap_shl4(v) {
            return true;
        }
        if let V::Inst(id) = v
            && let Op::Select(_, t, f) = self.insts[id as usize].op
        {
            if is_in_heap_shl4(t) && self.max_u32(f, 4) <= 12 {
                return true;
            }
            if is_in_heap_shl4(f) && self.max_u32(t, 4) <= 12 {
                return true;
            }
        }
        false
    }

    /// Intra-block scalar `rawBufferLoad.f32(mask=1, align=4)` vectorization:
    /// merges runs of 2..=4 consecutive dword loads from the same handle within
    /// a side-effect-free segment whose offsets cannot wrap `2^32` (constants,
    /// `shifted(const, shift)`, or provably 8/16-byte-aligned bases + aligned
    /// chunk offsets) into a single 64/96/128-bit `rawBufferLoad` (`mask = 3/7/15`).
    fn coalesce_raw_loads(&mut self) -> bool {
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum BaseKey {
            Const(V),
            ShiftedConst(V, V),
            Aligned {
                handle: V,
                outer: Option<V>,
                base: V,
                chunk: u32,
                align_bytes: u32,
            },
            ShiftedAligned {
                handle: V,
                shift: V,
                base: V,
                chunk: u32,
                align_bytes: u32,
            },
        }
        #[derive(Clone, Copy)]
        struct ScalarLoad {
            id: u32,
            pos: usize,
            handle: V,
            byte_arg: V,
            delta: u32,
            max_end: u32,
        }

        let raw_load_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.rawBufferLoad.f32")
            .map(|i| i as u32);
        let Some(raw_load_fn) = raw_load_fn else {
            return false;
        };
        let binary_i32_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.binary.i32")
            .map(|i| i as u32);

        // Identify single-dword rawBufferLoad instructions whose only users
        // across the whole module are `Op::Extract(_, 0)`.
        let n_insts = self.insts.len();
        let mut is_cand = vec![false; n_insts];
        let mut any_cand = false;
        for blk in &self.blocks {
            for &id in &blk.body {
                if let Op::Call(f, args) = &self.insts[id as usize].op
                    && *f == raw_load_fn
                    && args.len() == 6
                    && self.int_k(args[0]).is_some_and(|(_, op)| op == 139)
                    && self.int_k(args[4]).is_some_and(|(_, mask)| mask == 1)
                    && self.int_k(args[5]).is_some_and(|(_, align)| align == 4)
                {
                    is_cand[id as usize] = true;
                    any_cand = true;
                }
            }
        }
        if !any_cand {
            return false;
        }

        let mut bad_user = vec![false; n_insts];
        let mut extract0_users: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(src) = v
                        && is_cand[src as usize]
                    {
                        bad_user[src as usize] = true;
                    }
                });
            }
            for &uid in &blk.body {
                match self.insts[uid as usize].op {
                    Op::Extract(V::Inst(src), 0) if is_cand[src as usize] => {
                        extract0_users.entry(src).or_default().push(uid);
                    }
                    _ => {
                        for_each_operand(&self.insts[uid as usize].op, |v| {
                            if let V::Inst(src) = v
                                && is_cand[src as usize]
                            {
                                bad_user[src as usize] = true;
                            }
                        });
                    }
                }
            }
            if let Some(Term::CondBr(V::Inst(src), _, _)) = blk.term
                && is_cand[src as usize]
            {
                bad_user[src as usize] = true;
            }
        }

        let peel_clamp = |m: &Self, v: V| -> V {
            if let Some(bf) = binary_i32_fn
                && let V::Inst(id) = v
                && let Op::Call(f, args) = &m.insts[id as usize].op
                && *f == bf
                && args.len() == 3
                && m.int_k(args[0]).is_some_and(|(_, op)| op == 40)
                && m.int_k(args[2]).is_some_and(|(_, lim)| lim == 0x7fff_ffc0)
            {
                args[1]
            } else {
                v
            }
        };

        let peel_shifted = |m: &Self, v: V| -> Option<(V, V)> {
            let V::Inst(sel_id) = v else { return None };
            let Op::Select(V::Inst(cmp_id), off, V::Inst(add_id)) = m.insts[sel_id as usize].op else {
                return None;
            };
            let Op::Bin(Bin::Add, a1, a2) = m.insts[add_id as usize].op else {
                return None;
            };
            let shift = if a1 == off {
                a2
            } else if a2 == off {
                a1
            } else {
                return None;
            };
            let is_wrap_cmp = match m.insts[cmp_id as usize].op {
                Op::Cmp(pred::IULT, x, y) => x == V::Inst(add_id) && y == shift,
                Op::Cmp(pred::IUGT, x, y) => x == shift && y == V::Inst(add_id),
                _ => false,
            };
            is_wrap_cmp.then_some((off, shift))
        };

        let is_safe_shift = |m: &Self, shift: V| -> bool {
            if m.known_zero_low_bits(shift, 6) >= 4 {
                return true;
            }
            // `listed_shift` selects between `in_heap` (`shl _, 4`, 16B-aligned)
            // and `placed_shift` (`(word >> 26) & 12`, max 12).
            if let V::Inst(id) = shift
                && let Op::Select(_, t, f) = m.insts[id as usize].op
                && m.known_zero_low_bits(t, 4) >= 4
                && m.max_u32(f, 4) <= 12
            {
                return true;
            }
            false
        };

        let split_aligned = |m: &Self, v: V| -> Option<(V, u32, u32, u32)> {
            if let V::Inst(id) = v
                && let Op::Bin(op @ (Bin::Add | Bin::Or), a, b) = m.insts[id as usize].op
            {
                for (base, k_v) in [(a, b), (b, a)] {
                    if let Some((_, k)) = m.int_k(k_v) {
                        let k = k as u32;
                        let z = m.known_zero_low_bits(base, 6);
                        if z >= 3 && (k & 3) == 0 {
                            if op == Bin::Or {
                                let zero_mask = if z >= 32 { u32::MAX } else { (1u32 << z) - 1 };
                                if (k & !zero_mask) != 0 {
                                    continue;
                                }
                            }
                            let align = if z >= 4 { 16 } else { 8 };
                            let chunk = k & !(align - 1);
                            let rem = k & (align - 1);
                            return Some((base, chunk, rem, align));
                        }
                    }
                }
            }
            let z = m.known_zero_low_bits(v, 6);
            if z >= 3 {
                let align = if z >= 4 { 16 } else { 8 };
                return Some((v, 0, 0, align));
            }
            None
        };

        let decompose = |m: &Self, handle: V, byte_arg: V| -> Option<(BaseKey, u32, u32)> {
            let inner = peel_clamp(m, byte_arg);
            if let Some((_, k)) = m.int_k(inner) {
                let k = k as u32;
                if (k & 3) == 0 && k <= 0x7fff_ffc0 {
                    return Some((BaseKey::Const(handle), k, 0x7fff_ffc0));
                }
                return None;
            }
            if let Some((off, shift)) = peel_shifted(m, inner) {
                if let Some((_, k)) = m.int_k(off) {
                    let k = k as u32;
                    if (k & 3) == 0 && k <= 0x7fff_ffc0 {
                        return Some((BaseKey::ShiftedConst(handle, shift), k, 0x7fff_ffc0));
                    }
                    return None;
                }
                if is_safe_shift(m, shift)
                    && let Some((base, chunk, rem, align)) = split_aligned(m, off)
                {
                    return Some((
                        BaseKey::ShiftedAligned {
                            handle,
                            shift,
                            base,
                            chunk,
                            align_bytes: align,
                        },
                        rem,
                        align,
                    ));
                }
                return None;
            }
            if m.is_table_shift(inner) {
                return Some((BaseKey::ShiftedConst(handle, inner), 0, 0x7fff_ffc0));
            }
            // Plain `Add(off, shift)` when `shifted()` wrap-check was folded away:
            if let V::Inst(id) = inner
                && let Op::Bin(Bin::Add, a, b) = m.insts[id as usize].op
            {
                for (shift, off) in [(a, b), (b, a)] {
                    if m.is_table_shift(shift) {
                        if let Some((_, k)) = m.int_k(off) {
                            let k = k as u32;
                            if (k & 3) == 0 && k <= 0x7fff_ffc0 {
                                return Some((BaseKey::ShiftedConst(handle, shift), k, 0x7fff_ffc0));
                            }
                        } else if let Some((base, chunk, rem, align)) = split_aligned(m, off) {
                            return Some((
                                BaseKey::ShiftedAligned {
                                    handle,
                                    shift,
                                    base,
                                    chunk,
                                    align_bytes: align,
                                },
                                rem,
                                align,
                            ));
                        }
                    }
                }
            }
            // Single-base aligned `base [+ k]` FIRST so `Add(base, 16)` is never
            // misclassified as two-variable `Add(outer=base, rhs=Const(16))`!
            if let Some((base, chunk, rem, align)) = split_aligned(m, inner) {
                return Some((
                    BaseKey::Aligned {
                        handle,
                        outer: None,
                        base,
                        chunk,
                        align_bytes: align,
                    },
                    rem,
                    align,
                ));
            }
            // Two-variable `Add(outer, base [+ k])` (e.g. `table_constants`: `in_heap + (row | 8)`):
            if let V::Inst(id) = inner
                && let Op::Bin(Bin::Add, a, b) = m.insts[id as usize].op
                && m.int_k(a).is_none()
                && m.int_k(b).is_none()
            {
                for (outer, rhs) in [(a, b), (b, a)] {
                    let zo = m.known_zero_low_bits(outer, 6);
                    if zo >= 3
                        && let Some((base, chunk_b, rem_b, align_b)) = split_aligned(m, rhs)
                    {
                        let align_o = if zo >= 4 { 16 } else { 8 };
                        let align = align_o.min(align_b);
                        let k = chunk_b.wrapping_add(rem_b);
                        let chunk = k & !(align - 1);
                        let rem = k & (align - 1);
                        let (lo, hi) = if outer <= base { (outer, base) } else { (base, outer) };
                        return Some((
                            BaseKey::Aligned {
                                handle,
                                outer: Some(lo),
                                base: hi,
                                chunk,
                                align_bytes: align,
                            },
                            rem,
                            align,
                        ));
                    }
                }
            }
            None
        };

        let effects = self.effects();
        let mut changed = false;
        let mut mask_consts: [Option<V>; 5] = [None; 5];

        for b in 0..self.blocks.len() {
            let body_len = self.blocks[b].body.len();
            if body_len < 2 {
                continue;
            }
            let mut pos_in_block: FxHashMap<u32, usize> = FxHashMap::default();
            for (pos, &id) in self.blocks[b].body.iter().enumerate() {
                pos_in_block.insert(id, pos);
            }

            // Collect segments separated by `Effect::Writes` instructions.
            let mut seg_start = 0usize;
            let mut to_remove: HashSet<u32> = HashSet::new();
            let mut hoists: Vec<(u32, usize)> = Vec::new();
            let mut pending_mask_updates: Vec<(u32, u8)> = Vec::new();
            let mut pending_extract_rewrites: Vec<(u32, u32, u32)> = Vec::new();

            while seg_start < body_len {
                let mut seg_end = seg_start;
                while seg_end < body_len {
                    let id = self.blocks[b].body[seg_end];
                    if self.class(&effects, id) == Effect::Writes {
                        break;
                    }
                    seg_end += 1;
                }
                if seg_end - seg_start >= 2 {
                    let mut key_order: Vec<BaseKey> = Vec::new();
                    let mut groups: FxHashMap<BaseKey, Vec<ScalarLoad>> = FxHashMap::default();
                    for pos in seg_start..seg_end {
                        let id = self.blocks[b].body[pos];
                        if !is_cand[id as usize] || bad_user[id as usize] {
                            continue;
                        }
                        let Op::Call(_, args) = &self.insts[id as usize].op else {
                            continue;
                        };
                        let (handle, byte_arg) = (args[1], args[2]);
                        let Some((key, delta, max_end)) = decompose(self, handle, byte_arg) else {
                            continue;
                        };
                        let list = groups.entry(key).or_insert_with(|| {
                            key_order.push(key);
                            Vec::new()
                        });
                        list.push(ScalarLoad {
                            id,
                            pos,
                            handle,
                            byte_arg,
                            delta,
                            max_end,
                        });
                    }

                    for key in key_order {
                        let Some(mut loads) = groups.remove(&key) else {
                            continue;
                        };
                        if loads.len() < 2 {
                            continue;
                        }
                        loads.sort_by_key(|l| (l.delta, l.pos));
                        // Keep only the first load per delta (duplicates handled by `LOADS`).
                        let mut uniq: Vec<ScalarLoad> = Vec::with_capacity(loads.len());
                        for l in loads {
                            if uniq.last().is_none_or(|p| p.delta != l.delta) {
                                uniq.push(l);
                            }
                        }

                        let mut idx = 0;
                        while idx < uniq.len() {
                            let l0 = uniq[idx];
                            let mut run_len = 1usize;
                            while run_len < 4
                                && idx + run_len < uniq.len()
                                && uniq[idx + run_len].delta == l0.delta + 4 * run_len as u32
                                && l0.delta + 4 * (run_len as u32 + 1) <= l0.max_end
                            {
                                run_len += 1;
                            }
                            if run_len >= 2 {
                                let run = &uniq[idx..idx + run_len];
                                let min_pos = run.iter().map(|l| l.pos).min().unwrap();
                                let can_hoist = if l0.pos == min_pos {
                                    true
                                } else {
                                    let op_ready = |v: V| match v {
                                        V::Inst(src) => pos_in_block
                                            .get(&src)
                                            .is_none_or(|&p| p < min_pos),
                                        _ => true,
                                    };
                                    op_ready(l0.handle) && op_ready(l0.byte_arg)
                                };
                                // If `l0` can't hoist before earlier members, only take members
                                // that appear after `l0` in contiguous delta order.
                                let eff_len = if can_hoist {
                                    run_len
                                } else {
                                    let mut n = 1;
                                    while n < run_len && run[n].pos > l0.pos {
                                        n += 1;
                                    }
                                    n
                                };
                                if eff_len >= 2 {
                                    let mask = (1u8 << eff_len) - 1;
                                    pending_mask_updates.push((l0.id, mask));
                                    if can_hoist && l0.pos > min_pos {
                                        hoists.push((l0.id, min_pos));
                                    }
                                    for (ch, item) in run[1..eff_len].iter().enumerate() {
                                        to_remove.insert(item.id);
                                        if let Some(users) = extract0_users.get(&item.id) {
                                            for &uid in users {
                                                pending_extract_rewrites.push((uid, l0.id, ch as u32 + 1));
                                            }
                                        }
                                    }
                                    changed = true;
                                    idx += eff_len;
                                    continue;
                                }
                            }
                            idx += 1;
                        }
                    }
                }
                seg_start = seg_end + 1;
            }

            if !pending_mask_updates.is_empty() {
                for (id, mask) in pending_mask_updates {
                    let count = mask.count_ones() as usize;
                    let mask_v = match mask_consts[count] {
                        Some(v) => v,
                        None => {
                            let v = self.i8(mask);
                            mask_consts[count] = Some(v);
                            v
                        }
                    };
                    if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                        args[4] = mask_v;
                    }
                }
                for (uid, l0_id, ch) in pending_extract_rewrites {
                    self.insts[uid as usize].op = Op::Extract(V::Inst(l0_id), ch);
                }
                if !hoists.is_empty() {
                    let mut hoist_set: HashSet<u32> = HashSet::with_capacity(hoists.len());
                    let mut by_pos: FxHashMap<usize, Vec<u32>> = FxHashMap::default();
                    for (id, target_pos) in hoists {
                        hoist_set.insert(id);
                        by_pos.entry(target_pos).or_default().push(id);
                    }
                    let old_body = std::mem::take(&mut self.blocks[b].body);
                    let mut new_body = Vec::with_capacity(old_body.len());
                    for (pos, id) in old_body.into_iter().enumerate() {
                        if let Some(moved) = by_pos.remove(&pos) {
                            new_body.extend(moved);
                        }
                        if !to_remove.contains(&id) && !hoist_set.contains(&id) {
                            new_body.push(id);
                        }
                    }
                    self.blocks[b].body = new_body;
                } else {
                    self.blocks[b].body.retain(|id| !to_remove.contains(id));
                }
            }
        }
        changed
    }

    /// Rewrites all operand references in phis, bodies, and conditional branches
    /// according to `repl`.
    fn apply_replacements(&mut self, repl: &[Option<V>]) {
        for blk in &mut self.blocks {
            for &p in &blk.phis {
                map_operands(&mut self.insts[p as usize].op, |v| resolve(repl, v));
            }
            for &i in &blk.body {
                map_operands(&mut self.insts[i as usize].op, |v| resolve(repl, v));
            }
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(repl, c), t, f));
            }
        }
    }

    /// Whole-CFG LCA hoisting of repeated immutable host table reads
    /// (`SLOT_TABLES` / `SLOT_SHIFTS` / `SLOT_STRIDES`) and their downstream
    /// pure descriptor-handle/shift decode chains (`extract -> bitcast ->
    /// in_heap -> UMin -> createHandleFromHeap -> annotateHandle -> shift`).
    fn hoist_table_reads_to_lca(&mut self) -> bool {
        if self.blocks.len() < 3 {
            return false;
        }
        let tree = self.dominator_tree();
        let ff = self.fixed_funcs();
        let binary_i32_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.binary.i32")
            .map(|i| i as u32);
        let heap_handle_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.createHandleFromHeap")
            .map(|i| i as u32);

        let n_blocks = self.blocks.len();
        let mut dom_depth = vec![0usize; n_blocks];
        for &b in &tree.order {
            if b != 0 && tree.idom[b] != usize::MAX {
                dom_depth[b] = dom_depth[tree.idom[b]] + 1;
            }
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                def_block[p as usize] = b;
            }
            for &i in &self.blocks[b].body {
                def_block[i as usize] = b;
            }
        }

        let peel_umin = |m: &Self, v: V| -> V {
            if let Some(bf) = binary_i32_fn
                && let V::Inst(id) = v
                && let Op::Call(f, args) = &m.insts[id as usize].op
                && *f == bf
                && args.len() == 3
                && m.int_k(args[0]).is_some_and(|(_, op)| op == 40)
                && m.int_k(args[2]).is_some_and(|(_, lim)| lim == 0x7fff_ffc0)
            {
                args[1]
            } else {
                v
            }
        };

        let decompose_off = |m: &Self, v: V| -> (Option<V>, u32) {
            let inner = peel_umin(m, v);
            if let Some((_, k)) = m.int_k(inner) {
                return (None, k as u32);
            }
            if let V::Inst(id) = inner
                && let Op::Bin(op @ (Bin::Add | Bin::Or), a, b) = m.insts[id as usize].op
            {
                for (base, k_v) in [(a, b), (b, a)] {
                    if let Some((_, k)) = m.int_k(k_v) {
                        let k = k as u32;
                        if op == Bin::Add {
                            return (Some(base), k);
                        }
                        let z = m.known_zero_low_bits(base, 6);
                        let zero_mask = if z >= 32 { u32::MAX } else { (1u32 << z) - 1 };
                        if (k & !zero_mask) == 0 {
                            return (Some(base), k);
                        }
                    }
                }
            }
            (Some(inner), 0)
        };

        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        struct TableReadKey {
            func: u32,
            handle: V,
            base: Option<V>,
            off: u32,
            elem_off: V,
            mask: V,
            align: V,
        }

        let mut key_order: Vec<TableReadKey> = Vec::new();
        let mut groups: FxHashMap<TableReadKey, Vec<(usize, u32)>> = FxHashMap::default();
        for &b in &tree.order {
            for &id in &self.blocks[b].body {
                if !self.fixed_read(id, false, &ff) {
                    continue;
                }
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                if args.len() != 6 || !self.int_k(args[0]).is_some_and(|(_, op)| op == 139) {
                    continue;
                }
                let (base, off) = decompose_off(self, args[2]);
                let key = TableReadKey {
                    func: *f,
                    handle: args[1],
                    base,
                    off,
                    elem_off: args[3],
                    mask: args[4],
                    align: args[5],
                };
                let entry = groups.entry(key).or_insert_with(|| {
                    key_order.push(key);
                    Vec::new()
                });
                entry.push((b, id));
            }
        }

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut removed: HashSet<u32> = HashSet::new();
        let mut table_derived: Vec<bool> = vec![false; self.insts.len()];
        let mut changed = false;

        let op_doms = |def_block: &[usize], idom: &[usize], v: V, target: usize| -> bool {
            match v {
                V::Inst(id) => {
                    let db = def_block[id as usize];
                    db != usize::MAX && dominates(idom, db, target)
                }
                _ => true,
            }
        };

        for key in key_order {
            let Some(occs) = groups.remove(&key) else {
                continue;
            };
            if occs.len() < 2 {
                continue;
            }
            let mut lca = occs[0].0;
            let mut all_same = true;
            for &(b, _) in &occs[1..] {
                if b != occs[0].0 {
                    all_same = false;
                }
                lca = dom_lca(&tree.idom, &dom_depth, lca, b);
            }
            if all_same || occs.iter().any(|&(b, _)| b == lca) {
                continue;
            }
            if !op_doms(&def_block, &tree.idom, key.handle, lca) {
                continue;
            }
            if let Some(base) = key.base
                && !op_doms(&def_block, &tree.idom, base, lca)
            {
                continue;
            }
            let op_code = self.i32(139);
            let mut off_v = match key.base {
                None => self.i32(key.off),
                Some(base) if key.off == 0 => base,
                Some(base) => {
                    let kc = self.i32(key.off);
                    let v = self.bin(lca, Bin::Add, base, kc);
                    if let V::Inst(nid) = v {
                        def_block.push(lca);
                        repl.push(None);
                        table_derived.push(false);
                        debug_assert_eq!(nid as usize, def_block.len() - 1);
                    }
                    v
                }
            };
            if self.max_u32(off_v, 6) > 0x7fff_ffc0 {
                let Some(bf) = binary_i32_fn else {
                    continue;
                };
                let op40 = self.i32(40);
                let lim = self.i32(0x7fff_ffc0);
                let v = self.call(lca, V::Func(bf), vec![op40, off_v, lim]);
                if let V::Inst(nid) = v {
                    def_block.push(lca);
                    repl.push(None);
                    table_derived.push(false);
                    debug_assert_eq!(nid as usize, def_block.len() - 1);
                }
                off_v = v;
            }
            let hoisted = self.call(
                lca,
                V::Func(key.func),
                vec![op_code, key.handle, off_v, key.elem_off, key.mask, key.align],
            );
            let V::Inst(hid) = hoisted else {
                continue;
            };
            def_block.push(lca);
            repl.push(None);
            table_derived.push(true);
            debug_assert_eq!(hid as usize, def_block.len() - 1);
            for &(_, occ_id) in &occs {
                repl[occ_id as usize] = Some(hoisted);
                removed.insert(occ_id);
            }
            changed = true;
        }

        if !changed {
            return false;
        }
        self.apply_replacements(&repl);
        for blk in &mut self.blocks {
            blk.body.retain(|id| !removed.contains(id));
        }

        // Phase 2: Iteratively hoist pure handle/shift decode chains that
        // depend on hoisted table loads (`extract -> bitcast -> in_heap ->
        // UMin(slot, limit) -> createHandleFromHeap -> annotateHandle -> shift`).
        // Keep uniform and non-uniform `createHandleFromHeap` index values in
        // separate groups (amdxc64 null deref at +0x861b9f when merged, #208).
        for _round in 0..12 {
            let index_kinds = self.heap_index_kinds();
            let mut hash_order: Vec<u64> = Vec::new();
            let mut buckets: FxHashMap<u64, Vec<(u8, Vec<(usize, u32)>)>> = FxHashMap::default();
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    let eligible = match &self.insts[id as usize].op {
                        Op::Extract(..)
                        | Op::Cast(Cast::Bitcast | Cast::ZExt | Cast::Trunc, ..)
                        | Op::Cmp(..)
                        | Op::Select(..) => true,
                        Op::Bin(op, ..) => !matches!(op, Bin::UDiv | Bin::URem),
                        Op::Call(f, args) => {
                            Some(*f) == heap_handle_fn
                                || Some(*f) == ff.annotate
                                || (Some(*f) == binary_i32_fn
                                    && args.len() == 3
                                    && self.int_k(args[0]).is_some_and(|(_, op)| op == 40))
                        }
                        _ => false,
                    };
                    if !eligible {
                        continue;
                    }
                    let mut uses_derived = false;
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(src) = v
                            && table_derived.get(src as usize).copied().unwrap_or(false)
                        {
                            uses_derived = true;
                        }
                    });
                    if !uses_derived {
                        continue;
                    }
                    let Some(h) = inst_key_hash(&self.insts, &self.types, id) else {
                        continue;
                    };
                    let id_kind = index_kinds[id as usize];
                    let list = buckets.entry(h).or_insert_with(|| {
                        hash_order.push(h);
                        Vec::new()
                    });
                    if let Some((grp_kind, grp)) = list.iter_mut().find(|(gk, g)| {
                        !(id_kind != 0 && *gk != 0 && id_kind != *gk)
                            && inst_key_eq(&self.insts, &self.types, g[0].1, id)
                    }) {
                        *grp_kind |= id_kind;
                        grp.push((b, id));
                    } else {
                        list.push((id_kind, vec![(b, id)]));
                    }
                }
            }

            let mut round_changed = false;
            let mut round_repl: Vec<Option<V>> = vec![None; self.insts.len()];
            let mut round_removed: HashSet<u32> = HashSet::new();
            let mut moved_to: Vec<(usize, u32)> = Vec::new();
            let mut moved_this_round: HashSet<u32> = HashSet::new();

            for h in hash_order {
                let Some(grps) = buckets.remove(&h) else {
                    continue;
                };
                for (_grp_kind, occs) in grps {
                    if occs.len() < 2 {
                        continue;
                    }
                    let mut lca = occs[0].0;
                    let mut all_same = true;
                    for &(b, _) in &occs[1..] {
                        if b != occs[0].0 {
                            all_same = false;
                        }
                        lca = dom_lca(&tree.idom, &dom_depth, lca, b);
                    }
                    if all_same || occs.iter().any(|&(b, _)| b == lca) {
                        continue;
                    }
                    let first_id = occs[0].1;
                    let mut all_ops_ready = true;
                    for_each_operand(&self.insts[first_id as usize].op, |v| {
                        if let V::Inst(src) = v {
                            let db = def_block[src as usize];
                            if db == usize::MAX
                                || !dominates(&tree.idom, db, lca)
                                || moved_this_round.contains(&src)
                                || round_removed.contains(&src)
                            {
                                all_ops_ready = false;
                            }
                        }
                    });
                    if !all_ops_ready {
                        continue;
                    }
                    moved_this_round.insert(first_id);
                    moved_to.push((lca, first_id));
                    round_removed.insert(first_id);
                    for &(_, occ_id) in &occs[1..] {
                        round_repl[occ_id as usize] = Some(V::Inst(first_id));
                        round_removed.insert(occ_id);
                    }
                    round_changed = true;
                }
            }

            if !round_changed {
                break;
            }
            for blk in &mut self.blocks {
                blk.body.retain(|id| !round_removed.contains(id));
            }
            for (lca, fid) in moved_to {
                self.blocks[lca].body.push(fid);
                def_block[fid as usize] = lca;
                table_derived[fid as usize] = true;
            }
            self.apply_replacements(&round_repl);
        }

        true
    }

    /// Zero-speculation natural-loop header LICM: moves pure speculatable
    /// instructions and immutable host table reads (`SLOT_TABLES` / `SLOT_SHIFTS`
    /// / `SLOT_STRIDES`) from each natural loop header (which executes
    /// unconditionally on every loop entry) into a dedicated preheader.
    fn hoist_loop_header_invariants(&mut self) -> bool {
        const MAX_HOIST_PER_LOOP: usize = 32;
        if self.blocks.len() < 2 {
            return false;
        }
        let tree = self.dominator_tree();
        let ff = self.fixed_funcs();

        // Discover natural loops grouped by header in RPO order.
        let mut header_order: Vec<usize> = Vec::new();
        let mut latches_by_header: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
        for &u in &tree.order {
            for &succ in successors(self.blocks[u].term).iter() {
                if succ != 0 && dominates(&tree.idom, succ, u) {
                    let list = latches_by_header.entry(succ).or_insert_with(|| {
                        header_order.push(succ);
                        Vec::new()
                    });
                    list.push(u);
                }
            }
        }
        if header_order.is_empty() {
            return false;
        }

        let mut loops: Vec<(usize, HashSet<usize>)> = Vec::with_capacity(header_order.len());
        for header in header_order {
            let latches = latches_by_header.remove(&header).unwrap_or_default();
            let mut body: HashSet<usize> = HashSet::new();
            body.insert(header);
            let mut stack = Vec::new();
            for l in latches {
                if body.insert(l) {
                    stack.push(l);
                }
            }
            while let Some(x) = stack.pop() {
                for &p in &tree.preds[x] {
                    if body.insert(p) {
                        stack.push(p);
                    }
                }
            }
            loops.push((header, body));
        }
        // Innermost loops first (stable sort keeps RPO tie-breaking deterministic).
        loops.sort_by_key(|(_, body)| body.len());

        let annotate_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.annotateHandle")
            .map(|i| i as u32);
        let heap_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.createHandleFromHeap")
            .map(|i| i as u32);
        let is_uniform_heap_srv = |m: &Self, h: V| -> bool {
            let (Some(afn), Some(hfn)) = (annotate_fn, heap_fn) else {
                return false;
            };
            let V::Inst(ann_id) = h else { return false };
            let Op::Call(af, aargs) = &m.insts[ann_id as usize].op else {
                return false;
            };
            if *af != afn || aargs.len() < 3 {
                return false;
            }
            let V::Inst(hf_id) = aargs[1] else { return false };
            let Op::Call(hf, hargs) = &m.insts[hf_id as usize].op else {
                return false;
            };
            if *hf != hfn || hargs.len() < 4 {
                return false;
            }
            // Require uniform (nonUniform == 0) heap handle.
            if !m.int_k(hargs[3]).is_some_and(|(_, nu)| nu == 0) {
                return false;
            }
            let V::Const(props) = aargs[2] else { return false };
            let Const::Aggregate(fields) = &m.consts[props as usize].1 else {
                return false;
            };
            // `kind & 0x1000 == 0` => read-only SRV (not UAV).
            matches!(
                fields.first().map(|&idx| &m.consts[idx as usize].1),
                Some(Const::Int(kind)) if (*kind & 0x1000) == 0
            )
        };
        let is_readonly_srv_load = |m: &Self, id: u32| -> bool {
            let Op::Call(f, args) = &m.insts[id as usize].op else {
                return false;
            };
            let full = m.funcs[*f as usize].name.as_str();
            let short = full.strip_prefix("dx.op.").unwrap_or(full);
            (short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"))
                && args.len() >= 2
                && is_uniform_heap_srv(m, args[1])
        };

        let is_hoistable = |m: &Self, id: u32, allow_srv_load: bool| -> bool {
            match &m.insts[id as usize].op {
                Op::Bin(op, _, rhs) => {
                    !matches!(op, Bin::UDiv | Bin::URem) || m.int_k(*rhs).is_some_and(|(_, d)| d != 0)
                }
                Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => true,
                Op::Load(ptr) => m.ptr_root(*ptr) == PtrRoot::ConstGlobal,
                Op::Call(f, _) => {
                    let full = m.funcs[*f as usize].name.as_str();
                    let short = full.strip_prefix("dx.op.").unwrap_or(full);
                    Self::is_speculatable_pure_call(short)
                        || short.starts_with("cbufferLoadLegacy")
                        || short.starts_with("getDimensions")
                        || matches!(
                            short,
                            "createHandleFromBinding" | "createHandleFromHeap" | "annotateHandle"
                        )
                        || m.fixed_read(id, false, &ff)
                        || (allow_srv_load && is_readonly_srv_load(m, id))
                }
                _ => false,
            }
        };

        let mut changed = false;
        for (header, body) in loops {
            let mut outside_preds: Vec<usize> = Vec::new();
            for &p in &tree.preds[header] {
                if !body.contains(&p) && !outside_preds.contains(&p) {
                    outside_preds.push(p);
                }
            }
            if outside_preds.is_empty() {
                continue;
            }
            // Verify all outside_preds still directly target `header` (an earlier
            // loop in this pass might have split one; next round will handle it).
            if !outside_preds
                .iter()
                .all(|&p| successors(self.blocks[p].term).contains(&header))
            {
                continue;
            }

            let mut in_loop_defs: HashSet<u32> = HashSet::new();
            let mut loop_has_write = false;
            for &b in &body {
                for &p in &self.blocks[b].phis {
                    in_loop_defs.insert(p);
                }
                for &i in &self.blocks[b].body {
                    in_loop_defs.insert(i);
                    match &self.insts[i as usize].op {
                        Op::Store(..) | Op::CmpXchg(..) | Op::AtomicRmw(..) => {
                            loop_has_write = true;
                        }
                        Op::Call(f, _) => {
                            if effect(&self.funcs[*f as usize]) == Effect::Writes {
                                loop_has_write = true;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let allow_srv_load = !loop_has_write && native_heap_bounds_enabled();

            let mut to_hoist: Vec<(usize, u32)> = Vec::new();
            for &id in &self.blocks[header].body {
                if to_hoist.len() >= MAX_HOIST_PER_LOOP {
                    break;
                }
                if !is_hoistable(self, id, allow_srv_load) {
                    continue;
                }
                let mut invariant = true;
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && in_loop_defs.contains(&src)
                    {
                        invariant = false;
                    }
                });
                if invariant {
                    in_loop_defs.remove(&id);
                    to_hoist.push((header, id));
                }
            }

            // In store-free tight loops (`body.len() <= 32`), also hoist up to 6
            // loop-invariant uniform Heap SRV loads (and their address ops /
            // `extractvalue`s) out of conditional loop blocks; hardware bounds
            // checking on Windows D3D12 guarantees fault-free speculation.
            if allow_srv_load && body.len() <= 32 {
                const MAX_SPEC_LOADS_PER_LOOP: usize = 6;
                let mut spec_loads = 0usize;
                let mut body_rpo: Vec<usize> = tree
                    .order
                    .iter()
                    .copied()
                    .filter(|b| *b != header && body.contains(b))
                    .collect();
                for b in body_rpo.drain(..) {
                    if to_hoist.len() >= MAX_HOIST_PER_LOOP || spec_loads >= MAX_SPEC_LOADS_PER_LOOP {
                        break;
                    }
                    // Identify loop-invariant uniform Heap SRV loads in `b`, then
                    // hoist their invariant address ops (same block) + load + extracts.
                    let mut wanted: HashSet<u32> = HashSet::new();
                    let blk_body = &self.blocks[b].body;
                    let mut inv_in_b: HashSet<u32> = HashSet::new();
                    for &id in blk_body {
                        let ok = match &self.insts[id as usize].op {
                            Op::Bin(Bin::Add | Bin::Or | Bin::Shl | Bin::And, _, _)
                            | Op::Extract(..) => true,
                            _ => is_readonly_srv_load(self, id),
                        };
                        if !ok {
                            continue;
                        }
                        let mut inv = true;
                        for_each_operand(&self.insts[id as usize].op, |v| {
                            if let V::Inst(src) = v
                                && in_loop_defs.contains(&src)
                                && !inv_in_b.contains(&src)
                            {
                                inv = false;
                            }
                        });
                        if inv {
                            inv_in_b.insert(id);
                            if is_readonly_srv_load(self, id) && spec_loads < MAX_SPEC_LOADS_PER_LOOP {
                                spec_loads += 1;
                                wanted.insert(id);
                                // Pull in any same-block invariant address operand.
                                let mut work = vec![id];
                                while let Some(w) = work.pop() {
                                    for_each_operand(&self.insts[w as usize].op, |v| {
                                        if let V::Inst(src) = v
                                            && inv_in_b.contains(&src)
                                            && wanted.insert(src)
                                        {
                                            work.push(src);
                                        }
                                    });
                                }
                            } else if let Op::Extract(V::Inst(src), _) = self.insts[id as usize].op
                                && wanted.contains(&src)
                            {
                                wanted.insert(id);
                            }
                        }
                    }
                    if !wanted.is_empty() {
                        for &id in blk_body {
                            if wanted.contains(&id) && to_hoist.len() < MAX_HOIST_PER_LOOP {
                                in_loop_defs.remove(&id);
                                to_hoist.push((b, id));
                            }
                        }
                    }
                }
            }

            if to_hoist.is_empty() {
                continue;
            }

            // Reuse existing dedicated preheader if `outside_preds` is a single
            // unconditional `Br(header)` block; otherwise insert an on-demand
            // preheader block so hoisted instructions execute iff the loop runs.
            let pre = if outside_preds.len() == 1
                && matches!(self.blocks[outside_preds[0]].term, Some(Term::Br(t)) if t == header)
            {
                outside_preds[0]
            } else {
                let pre = self.new_block();
                self.terminate(pre, Term::Br(header));
                for &p in &outside_preds {
                    match self.blocks[p].term {
                        Some(Term::Br(t)) if t == header => {
                            self.blocks[p].term = Some(Term::Br(pre));
                        }
                        Some(Term::CondBr(c, t, f)) => {
                            let nt = if t == header { pre } else { t };
                            let nf = if f == header { pre } else { f };
                            self.blocks[p].term = Some(Term::CondBr(c, nt, nf));
                        }
                        _ => {}
                    }
                }
                let header_phis = self.blocks[header].phis.clone();
                for p_id in header_phis {
                    let ty = self.insts[p_id as usize].ty;
                    let (stay, out): (Vec<(V, usize)>, Vec<(V, usize)>) = {
                        let Op::Phi(ref inc) = self.insts[p_id as usize].op else {
                            continue;
                        };
                        inc.iter()
                            .copied()
                            .partition(|&(_, from)| !outside_preds.contains(&from))
                    };
                    if out.is_empty() {
                        continue;
                    }
                    let mut new_inc = stay;
                    let first_v = out[0].0;
                    if out.iter().all(|&(v, _)| v == first_v) {
                        new_inc.push((first_v, pre));
                    } else {
                        let pre_phi = self.phi(pre, ty);
                        if let V::Inst(ppid) = pre_phi {
                            self.insts[ppid as usize].op = Op::Phi(out);
                        }
                        new_inc.push((pre_phi, pre));
                    }
                    self.insts[p_id as usize].op = Op::Phi(new_inc);
                }
                pre
            };

            let mut by_blk: FxHashMap<usize, HashSet<u32>> = FxHashMap::default();
            for &(b, id) in &to_hoist {
                by_blk.entry(b).or_default().insert(id);
            }
            for (b, set) in by_blk {
                self.blocks[b].body.retain(|id| !set.contains(id));
            }
            self.blocks[pre].body.extend(to_hoist.into_iter().map(|(_, id)| id));
            changed = true;
        }

        changed
    }

    /// Bit-exact algebraic collapsing of nested `select` trees (common in RDNA2
    /// `exec`-predicated pixel shaders such as `ps_02_19acd330` and `ps_12_4b3d2c8f`):
    ///
    /// 1. `select c2, (select c1, a, b), b` -> `select (and c2, c1), a, b`
    ///    and `select c2, a, (select c1, a, b)` -> `select (or c2, c1), a, b`
    ///    (when the inner `select` is single-use, keeping instruction count <= original
    ///    and letting identical `and`/`or` condition chains CSE across leaves).
    /// 2. `select cond, (select k, a, x), (select k, a, y)` -> `select k, a, (select cond, x, y)`
    ///    and `select cond, (select k, x, b), (select k, y, b)` -> `select k, (select cond, x, y), b`
    ///    (when both inner `select`s are single-use: 3 selects -> 2 selects, factoring
    ///    shared outer lane masks to the root of binary select trees).
    fn fold_select_trees(&mut self) -> bool {
        let n = self.insts.len();
        let mut uses = vec![0u32; n];
        for blk in &self.blocks {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(id) = v {
                        uses[id as usize] = uses[id as usize].saturating_add(1);
                    }
                });
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v {
                        uses[src as usize] = uses[src as usize].saturating_add(1);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(c), _, _)) = blk.term {
                uses[c as usize] = uses[c as usize].saturating_add(1);
            }
        }

        let mut changed = false;
        for b in 0..self.blocks.len() {
            if self.blocks[b].body.is_empty() {
                continue;
            }
            let old_body = std::mem::take(&mut self.blocks[b].body);
            let mut new_body = Vec::with_capacity(old_body.len());
            for id in old_body {
                let ty = self.insts[id as usize].ty;
                if let Op::Select(c2, t, f) = self.insts[id as usize].op {
                    let i1_ty = self.type_of(c2);
                    // Rule 1a: `select c2, (select c1, a, b), b` -> `select (and c2, c1), a, b`
                    if let V::Inst(tid) = t
                        && uses[tid as usize] == 1
                        && let Op::Select(c1, a, b_arm) = self.insts[tid as usize].op
                        && b_arm == f
                    {
                        let k_id = self.insts.len() as u32;
                        self.insts.push(Inst { ty: i1_ty, op: Op::Bin(Bin::And, c2, c1) });
                        uses.push(1);
                        self.insts[id as usize].op = Op::Select(V::Inst(k_id), a, f);
                        uses[tid as usize] = 0;
                        new_body.push(k_id);
                        new_body.push(id);
                        changed = true;
                        continue;
                    }
                    // Rule 1b: `select c2, a, (select c1, a, b)` -> `select (or c2, c1), a, b`
                    if let V::Inst(fid) = f
                        && uses[fid as usize] == 1
                        && let Op::Select(c1, a_arm, b_arm) = self.insts[fid as usize].op
                        && a_arm == t
                    {
                        let k_id = self.insts.len() as u32;
                        self.insts.push(Inst { ty: i1_ty, op: Op::Bin(Bin::Or, c2, c1) });
                        uses.push(1);
                        self.insts[id as usize].op = Op::Select(V::Inst(k_id), t, b_arm);
                        uses[fid as usize] = 0;
                        new_body.push(k_id);
                        new_body.push(id);
                        changed = true;
                        continue;
                    }
                    // Rule 2: common outer mask factoring across both arms.
                    if let (V::Inst(tid), V::Inst(fid)) = (t, f)
                        && tid != fid
                        && uses[tid as usize] == 1
                        && uses[fid as usize] == 1
                        && let Op::Select(kt, at, xt) = self.insts[tid as usize].op
                        && let Op::Select(kf, af, xf) = self.insts[fid as usize].op
                        && kt == kf
                    {
                        if at == af {
                            let inner_id = self.insts.len() as u32;
                            self.insts.push(Inst { ty, op: Op::Select(c2, xt, xf) });
                            uses.push(1);
                            self.insts[id as usize].op = Op::Select(kt, at, V::Inst(inner_id));
                            uses[tid as usize] = 0;
                            uses[fid as usize] = 0;
                            new_body.push(inner_id);
                            new_body.push(id);
                            changed = true;
                            continue;
                        }
                        if xt == xf {
                            let inner_id = self.insts.len() as u32;
                            self.insts.push(Inst { ty, op: Op::Select(c2, at, af) });
                            uses.push(1);
                            self.insts[id as usize].op = Op::Select(kt, V::Inst(inner_id), xt);
                            uses[tid as usize] = 0;
                            uses[fid as usize] = 0;
                            new_body.push(inner_id);
                            new_body.push(id);
                            changed = true;
                            continue;
                        }
                    }
                }
                new_body.push(id);
            }
            self.blocks[b].body = new_body;
        }
        changed
    }

    /// Strips redundant `UMin(off, 0x7FFF_FFC0 / 0x07FF_FFFF)` clamps on
    /// descriptor-heap accesses (`createHandleFromHeap`) where native Windows
    /// D3D12 hardware bounds checking guarantees out-of-bounds reads return 0
    /// and out-of-bounds writes/atomics are dropped without MMU faults.
    ///
    /// Keeps `UMin` on all Root SRV/UAV (`createHandleFromBinding`) accesses
    /// and on unaligned multi-dword Heap UAV accesses (where hardware
    /// component-wise `0xFFFFFFFC + 4` wraparound can touch offset 0).
    fn strip_redundant_bounds_clamps(&mut self) -> bool {
        let binary_i32_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.binary.i32")
            .map(|i| i as u32);
        let Some(binary_i32_fn) = binary_i32_fn else {
            return false;
        };
        let annotate_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.annotateHandle")
            .map(|i| i as u32);
        let heap_fn = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.createHandleFromHeap")
            .map(|i| i as u32);
        let (Some(annotate_fn), Some(heap_fn)) = (annotate_fn, heap_fn) else {
            return false;
        };

        let heap_handle_is_uav = |m: &Self, h: V| -> Option<bool> {
            let V::Inst(ann_id) = h else { return None };
            let Op::Call(af, aargs) = &m.insts[ann_id as usize].op else {
                return None;
            };
            if *af != annotate_fn || aargs.len() < 3 {
                return None;
            }
            let V::Inst(hf_id) = aargs[1] else { return None };
            let Op::Call(hf, _) = &m.insts[hf_id as usize].op else {
                return None;
            };
            if *hf != heap_fn {
                return None;
            }
            let V::Const(props) = aargs[2] else { return None };
            let Const::Aggregate(fields) = &m.consts[props as usize].1 else {
                return None;
            };
            match fields.first().map(|&idx| &m.consts[idx as usize].1) {
                Some(Const::Int(kind)) => Some((*kind & 0x1000) != 0),
                _ => None,
            }
        };

        let mut rewrites: Vec<(u32, usize, V)> = Vec::new();
        for blk in &self.blocks {
            for &id in &blk.body {
                let Op::Call(_, args) = &self.insts[id as usize].op else {
                    continue;
                };
                let Some((_, opcode)) = args.first().and_then(|&v| self.int_k(v)) else {
                    continue;
                };
                let (at, limit) = match opcode {
                    139 | 140 | 79 => (2usize, 0x7fff_ffc0u64),
                    68 | 69 => (2usize, 0x07ff_ffffu64),
                    78 => (3usize, 0x7fff_ffc0u64),
                    _ => continue,
                };
                if args.len() <= at {
                    continue;
                }
                let Some(is_uav) = heap_handle_is_uav(self, args[1]) else {
                    continue;
                };
                let V::Inst(cid) = args[at] else {
                    continue;
                };
                let Op::Call(cf, cargs) = &self.insts[cid as usize].op else {
                    continue;
                };
                if *cf != binary_i32_fn
                    || cargs.len() != 3
                    || !self.int_k(cargs[0]).is_some_and(|(_, op)| op == 40)
                    || !self.int_k(cargs[2]).is_some_and(|(_, lim)| lim == limit)
                {
                    continue;
                }
                let inner = cargs[1];
                let safe = match opcode {
                    68 | 69 | 78 | 79 => true,
                    139 if !is_uav => true,
                    139 | 140 => {
                        let mask_idx = if opcode == 139 { 4 } else { 8 };
                        let mask = args
                            .get(mask_idx)
                            .and_then(|&v| self.int_k(v))
                            .map(|(_, m)| m as u32)
                            .unwrap_or(15);
                        if mask <= 1 {
                            true
                        } else if mask <= 3 {
                            self.known_zero_low_bits(inner, 6) >= 3
                                || self.max_u32(inner, 6) <= 0xffff_fff4
                        } else {
                            self.known_zero_low_bits(inner, 6) >= 4
                                || self.max_u32(inner, 6) <= 0xffff_ffec
                        }
                    }
                    _ => false,
                };
                if safe {
                    rewrites.push((id, at, inner));
                }
            }
        }
        if rewrites.is_empty() {
            return false;
        }
        for (id, at, inner) in rewrites {
            if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                args[at] = inner;
            }
        }
        true
    }

    /// Upgrades `rawBufferLoad` alignment argument from 4 to 8 or 16 when the
    /// final byte offset is provably 8- or 16-byte aligned and the load reads
    /// multiple dwords.
    fn upgrade_raw_load_alignments(&mut self) -> bool {
        let mut updates: Vec<(u32, u32)> = Vec::new();
        for blk in &self.blocks {
            for &id in &blk.body {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                if args.len() != 6
                    || !self.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad.")
                    || !self.int_k(args[0]).is_some_and(|(_, op)| op == 139)
                    || !self.int_k(args[5]).is_some_and(|(_, a)| a == 4)
                {
                    continue;
                }
                let Some((_, mask)) = self.int_k(args[4]) else {
                    continue;
                };
                if mask <= 1 {
                    continue;
                }
                let z = self.known_zero_low_bits(args[2], 6);
                let align = if z >= 4 && mask >= 7 {
                    16
                } else if z >= 3 {
                    8
                } else {
                    4
                };
                if align > 4 {
                    updates.push((id, align));
                }
            }
        }
        if updates.is_empty() {
            return false;
        }
        let mut c8: Option<V> = None;
        let mut c16: Option<V> = None;
        for (id, align) in updates {
            let v = if align == 16 {
                *c16.get_or_insert_with(|| self.i32(16))
            } else {
                *c8.get_or_insert_with(|| self.i32(8))
            };
            if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                args[5] = v;
            }
        }
        true
    }

    /// Constant bitcast `from -> to` without emitting an instruction,
    /// rejecting signaling-NaN integer bit patterns into `f32`.
    fn const_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        let V::Const(c) = v else { return None };
        let to_float = matches!(self.types.get(to.0 as usize)?, TypeDef::Float);
        match self.consts.get(c as usize)?.1 {
            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                let b32 = bits as u32;
                if (b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0 {
                    return None;
                }
                Some(self.f32(b32))
            }
            Const::Float(bits) if self.int_bits(to) == Some(32) => {
                Some(self.int_const(to, i64::from(bits as i32)))
            }
            Const::Undef => Some(self.undef(to)),
            _ => None,
        }
    }

    /// Reinterprets `v` (`from -> to`) for free when `v` is an inverse bitcast
    /// from `to` or a bitcastable constant.
    fn free_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return Some(z);
        }
        self.const_bitcast(v, from, to)
    }

    /// Whether a `dx.op.*` name is a pure value-only math intrinsic safe to
    /// execute speculatively (never accesses descriptors, resources, inputs,
    /// or memory, and never traps on any bit pattern).
    pub(super) fn is_speculatable_pure_call(name: &str) -> bool {
        let base = name.split('.').next().unwrap_or(name);
        matches!(
            base,
            "unary"
                | "unaryBits"
                | "binary"
                | "tertiary"
                | "quaternary"
                | "isSpecialFloat"
                | "legacyF16ToF32"
                | "legacyF32ToF16"
                | "bitcastI16toF16"
                | "bitcastF16toI16"
                | "makeDouble"
                | "splitDouble"
                | "dot2AddHalf"
                | "dot2"
                | "dot3"
                | "dot4"
        )
    }

    /// What kind of instruction `i` is for merging.
    fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    /// Whether the program holds a store to a buffer or an atomic (texture
    /// stores change no buffer).
    fn stores_to_buffers(&self) -> bool {
        let is_store: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        if !is_store.iter().any(|&s| s) {
            return false;
        }
        self.blocks.iter().flat_map(|blk| &blk.body).any(|&i| {
            matches!(self.insts[i as usize].op, Op::Call(f, _) if is_store[f as usize])
        })
    }

    fn fixed_funcs(&self) -> FixedFuncs {
        let mut buf_load = Vec::with_capacity(self.funcs.len());
        let mut annotate = None;
        let mut binding = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let name = f.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            buf_load.push(short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"));
            if name == "dx.op.annotateHandle" {
                annotate = Some(idx as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                binding = Some(idx as u32);
            }
        }
        FixedFuncs { buf_load, annotate, binding }
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in.
    fn fixed_read(&self, i: u32, every: bool, ff: &FixedFuncs) -> bool {
        let call = |v: V, expected_fn: Option<u32>| -> Option<&[V]> {
            let target = expected_fn?;
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (*f == target).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if !ff.buf_load[*f as usize] {
            return false;
        }
        if every {
            return true;
        }
        // The handle's binding: (first, last, space, class), class 0 an SRV.
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, ff.annotate)?;
            let made = call(*annotated.get(1)?, ff.binding)?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            Some(tables.contains(&field(0)?) && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    /// Traces a pointer operand through `Op::Gep` chains (bounded depth) to
    /// identify its underlying global address space.
    fn ptr_root(&self, mut ptr: V) -> PtrRoot {
        for _ in 0..16 {
            match ptr {
                V::Inst(g) => match &self.insts[g as usize].op {
                    Op::Gep(_, base, _) => ptr = *base,
                    _ => return PtrRoot::Unknown,
                },
                V::Global(g) => {
                    let global = &self.globals[g as usize];
                    if global.init.is_some() {
                        return PtrRoot::ConstGlobal;
                    }
                    if global.space == 3 {
                        return PtrRoot::SharedGlobal;
                    }
                    return PtrRoot::Unknown;
                }
                _ => return PtrRoot::Unknown,
            }
        }
        PtrRoot::Unknown
    }

    /// Constant `mode` argument of a `dx.op.barrier(80, mode)` call.
    fn barrier_mode(&self, f: u32, args: &[V]) -> Option<u64> {
        if self.funcs[f as usize].name != "dx.op.barrier" {
            return None;
        }
        if args.first().and_then(|&op| self.int_k(op)).map(|k| k.1) != Some(80) {
            return None;
        }
        args.get(1).and_then(|&m| self.int_k(m)).map(|k| k.1)
    }

    /// Whether a `dx.op.*` read call is proven to target a read-only SRV (never a UAV).
    fn is_readonly_srv_read(
        &self,
        i: u32,
        f: u32,
        args: &[V],
        every_buf_ro: bool,
        ff: &FixedFuncs,
    ) -> bool {
        if self.fixed_read(i, every_buf_ro, ff) {
            return true;
        }
        let name = self.funcs[f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        let is_srv_op = name.starts_with("sample")
            || name.starts_with("textureGather")
            || name.starts_with("textureLoad")
            || name.starts_with("bufferLoad")
            || name.starts_with("rawBufferLoad");
        if !is_srv_op {
            return false;
        }
        // Check handle annotation: bit 0x1000 marks a UAV; absent means SRV.
        let Some(&V::Inst(ann)) = args.get(1) else {
            return false;
        };
        let Op::Call(af, aargs) = &self.insts[ann as usize].op else {
            return false;
        };
        if self.funcs[*af as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Const(props)) = aargs.get(2) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return false;
        };
        match fields.first().map(|&idx| &self.consts[idx as usize].1) {
            Some(Const::Int(kind)) => (*kind & 0x1000) == 0,
            _ => false,
        }
    }

    /// Whether a `dx.op.*` call is a non-atomic, non-LDS sink store (stage outputs or
    /// buffer/texture stores) that does not read LDS and is unaffected by a TGSM-only barrier.
    fn is_non_lds_sink_store(&self, f: u32) -> bool {
        let name = self.funcs[f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        name.starts_with("storeOutput")
            || name.starts_with("storeVertexOutput")
            || name.starts_with("storePrimitiveOutput")
            || name == "emitIndices"
            || name.starts_with("bufferStore")
            || name.starts_with("rawBufferStore")
            || name.starts_with("textureStore")
    }

    /// Per instruction: how the handles `createHandleFromHeap` makes with it as their index
    /// take it, [`UNIFORM_INDEX`] and [`NON_UNIFORM_INDEX`] (0: none does).
    ///
    /// A buffer's size query gets a handle of its own with a non-uniform index (the lowering's
    /// `size_view_handle`: AMD's `amdxc64` crashes, null read at 0x8, when a `getDimensions`
    /// shares a uniform heap handle with the buffer's loads). Its index is computed apart from
    /// the loads' handle's, the same way: one value for both, after a merge of the two, crashes
    /// the same compiler again (22 compute programs of the title on an RX 9060/9070 XT, +0x861b9f).
    /// [`Self::merge`] and [`Self::hoist_table_reads_to_lca`] keep two such indices apart.
    fn heap_index_kinds(&self) -> Vec<u8> {
        let mut kinds = vec![0u8; self.insts.len()];
        for blk in &self.blocks {
            for &id in &blk.body {
                let Op::Call(f, args) = &self.insts[id as usize].op else { continue };
                if !self.funcs[*f as usize].name.starts_with("dx.op.createHandleFromHeap") {
                    continue;
                }
                // (opcode, index, samplerHeap, nonUniformIndex)
                let (Some(&V::Inst(index)), Some(&flag)) = (args.get(1), args.get(3)) else {
                    continue;
                };
                kinds[index as usize] |= match self.int_k(flag) {
                    Some((_, 0)) => UNIFORM_INDEX,
                    _ => NON_UNIFORM_INDEX,
                };
            }
        }
        kinds
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`], [`LOADS`], [`FIXED`] and [`BARRIERS`]: one walk over the
    /// dominator tree. Returns whether anything changed.
    fn merge(&mut self, passes: u32) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut index_kinds = self.heap_index_kinds();
        // Two values that index handles of different kinds stay two (see
        // `heap_index_kinds`); a merge makes the kept one index both kinds.
        let kinds_apart = |kinds: &[u8], i: u32, first: V| {
            let V::Inst(f) = first else { return false };
            let (a, b) = (kinds[i as usize], kinds[f as usize]);
            a != 0 && b != 0 && a != b
        };
        // A value kept apart from the first of its key (by kind, above) is the
        // first of its own kind for that key: later equal values of that kind
        // merge into it rather than each staying apart.
        let mut alt_known: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_known_undo: Vec<(u32, u8)> = Vec::new();
        let mut alt_read: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_joins: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let effects = self.effects();
        let tree = self.dominator_tree();
        let fixed_ctx =
            (passes & (FIXED | BARRIERS) != 0).then(|| (!self.stores_to_buffers(), self.fixed_funcs()));
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            // FOLD must preserve the same uniform/non-uniform distinction as REUSE (#6121).
                            if kinds_apart(&index_kinds, p, v) {
                                continue;
                            }
                            if let V::Inst(i) = v {
                                // The phi may be the only source of this kind.
                                index_kinds[i as usize] |= index_kinds[p as usize];
                            }
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known = InstSet::default();
        let mut known_undo: Vec<(u64, u32)> = Vec::new();
        // The reads of the block being walked since its last store.
        let mut read = InstSet::default();
        let mut facts = Facts::new(self.insts.len());
        let mut joins: FxHashMap<Vec<(usize, V)>, V> = FxHashMap::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, usize, usize, usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(known_mark, bits_mark, cmp_mark, alt_mark) => {
                    for (hash, idx) in known_undo.drain(known_mark..) {
                        known.remove(hash, idx);
                    }
                    for key in alt_known_undo.drain(alt_mark..) {
                        alt_known.remove(&key);
                    }
                    for idx in facts.bits_undo.drain(bits_mark..) {
                        facts.bits[idx as usize] = 0;
                    }
                    for k in facts.compares_undo.drain(cmp_mark..) {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            let known_mark = known_undo.len();
            let bits_mark = facts.bits_undo.len();
            let cmp_mark = facts.compares_undo.len();
            let alt_mark = alt_known_undo.len();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(&repl, c, b == t, &mut facts, 8);
            }
            let has_bits = !facts.bits_undo.is_empty();
            let known_bit = |facts_bits: &[u8], v: V| match v {
                V::Inst(idx) => match facts_bits[idx as usize] {
                    2 => yes,
                    1 => no,
                    _ => v,
                },
                _ => v,
            };
            read.clear();
            alt_read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                joins.clear();
                alt_joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    for &(v, from) in incoming {
                        key.push((from, resolve(&repl, v)));
                    }
                    key.sort_unstable();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&key) {
                        Some(&first) if !kinds_apart(&index_kinds, p, first) => {
                            if let V::Inst(f) = first {
                                index_kinds[f as usize] |= index_kinds[p as usize];
                            }
                            repl[p as usize] = Some(first);
                            changed = true;
                        }
                        Some(&first) => {
                            let V::Inst(f) = first else { unreachable!() };
                            let slot = (f, index_kinds[p as usize]);
                            match alt_joins.get(&slot) {
                                Some(&r) => {
                                    repl[p as usize] = Some(V::Inst(r));
                                    changed = true;
                                }
                                None => {
                                    alt_joins.insert(slot, p);
                                }
                            }
                        }
                        None => {
                            joins.insert(key, V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            let mut barriers = BarrierState::default();
            let mut dropped_kept = false;
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    if !has_bits {
                        return v;
                    }
                    let bit = known_bit(&facts.bits, v);
                    changed |= bit != v;
                    bit
                });
                if !facts.compares.is_empty()
                    && let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&canonical_cmp(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(&effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0,
                    Effect::Reads => passes & FIXED != 0
                        && fixed_ctx
                            .as_ref()
                            .is_some_and(|(every, ff)| self.fixed_read(i, *every, ff)),
                    _ => false,
                };
                if unchanging {
                    match known.get_or_insert(&self.insts, &self.types, i) {
                        Lookup::Hit(first) if !kinds_apart(&index_kinds, i, first) => {
                            if let V::Inst(f) = first {
                                index_kinds[f as usize] |= index_kinds[i as usize];
                            }
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                        Lookup::Hit(first) => {
                            let V::Inst(f) = first else { unreachable!() };
                            let slot = (f, index_kinds[i as usize]);
                            if let Some(&r) = alt_known.get(&slot) {
                                repl[i as usize] = Some(V::Inst(r));
                                changed = true;
                                continue;
                            }
                            alt_known.insert(slot, i);
                            alt_known_undo.push(slot);
                        }
                        Lookup::Inserted(hash) => known_undo.push((hash, i)),
                        Lookup::Unkeyable => {}
                    }
                }
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                if passes & LOADS != 0
                    && matches!(class, Effect::Reads | Effect::Lanes)
                    && let Lookup::Hit(first) = read.get_or_insert(&self.insts, &self.types, i)
                {
                    if !kinds_apart(&index_kinds, i, first) {
                        if let V::Inst(f) = first {
                            index_kinds[f as usize] |= index_kinds[i as usize];
                        }
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    let V::Inst(f) = first else { unreachable!() };
                    let slot = (f, index_kinds[i as usize]);
                    if let Some(&r) = alt_read.get(&slot) {
                        repl[i as usize] = Some(V::Inst(r));
                        changed = true;
                        continue;
                    }
                    alt_read.insert(slot, i);
                }
                if passes & BARRIERS != 0 {
                    match &self.insts[i as usize].op {
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                            barriers.reset();
                        }
                        Op::Load(ptr) => {
                            let root = self.ptr_root(*ptr);
                            barriers.on_load(root);
                        }
                        Op::Call(f, args) => {
                            let f = *f;
                            if self.funcs[f as usize].name == "dx.op.barrier" {
                                if let Some(mode) = self.barrier_mode(f, args) {
                                    // 1. Adjacent covered barrier: drop B2 if prev covers all its bits.
                                    if let Some(prev) = barriers.adj
                                        && (mode & prev) == mode
                                    {
                                        changed = true;
                                        continue;
                                    }
                                    // 2. RAR TGSM-only middle barrier bounded on the right by a covering group+TGSM barrier.
                                    if let RarState::AfterMid {
                                        anchor_mode,
                                        mid_mode,
                                        mid_pos,
                                        saw_lds_load: true,
                                    } = barriers.rar
                                        && (mode & 9) == 9
                                        && BarrierState::is_group_tgsm_only(mid_mode)
                                        && (mid_mode & anchor_mode) == mid_mode
                                        && (mid_mode & mode) == mid_mode
                                    {
                                        kept[mid_pos] = u32::MAX;
                                        dropped_kept = true;
                                        changed = true;
                                    }
                                    let pos = kept.len();
                                    barriers.adj = Some(mode);
                                    barriers.dead_tail =
                                        BarrierState::is_group_tgsm_only(mode).then_some(pos);
                                    barriers.rar = if (mode & 9) == 9 {
                                        match barriers.rar {
                                            RarState::AfterAnchor {
                                                anchor_mode,
                                                saw_lds_load: true,
                                            } if BarrierState::is_group_tgsm_only(mode)
                                                && (mode & anchor_mode) == mode =>
                                            {
                                                RarState::AfterMid {
                                                    anchor_mode,
                                                    mid_mode: mode,
                                                    mid_pos: pos,
                                                    saw_lds_load: false,
                                                }
                                            }
                                            _ => RarState::AfterAnchor {
                                                anchor_mode: mode,
                                                saw_lds_load: false,
                                            },
                                        }
                                    } else {
                                        RarState::None
                                    };
                                } else {
                                    barriers.reset();
                                }
                            } else {
                                match class {
                                    Effect::Pure => {}
                                    Effect::Reads => {
                                        if fixed_ctx.as_ref().is_some_and(|(every, ff)| {
                                            self.is_readonly_srv_read(i, f, args, *every, ff)
                                        }) {
                                            barriers.on_readonly_srv_read();
                                        } else {
                                            barriers.reset();
                                        }
                                    }
                                    Effect::Lanes => barriers.on_lanes(),
                                    Effect::Writes => {
                                        if self.is_non_lds_sink_store(f) {
                                            barriers.on_non_lds_sink_store();
                                        } else {
                                            barriers.reset();
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if class == Effect::Writes {
                    read.clear();
                    alt_read.clear();
                }
                kept.push(i);
            }
            if passes & BARRIERS != 0 && matches!(self.blocks[b].term, Some(Term::Ret)) {
                if let RarState::AfterMid {
                    mid_mode,
                    mid_pos,
                    saw_lds_load: true,
                    ..
                } = barriers.rar
                    && BarrierState::is_group_tgsm_only(mid_mode)
                {
                    kept[mid_pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                } else if let RarState::TailBeforeRet { mid_pos } = barriers.rar {
                    kept[mid_pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                }
                if let Some(pos) = barriers.dead_tail
                    && kept[pos] != u32::MAX
                {
                    kept[pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                }
            }
            if dropped_kept {
                kept.retain(|&x| x != u32::MAX);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = resolve(&repl, c);
                let c = if has_bits { known_bit(&facts.bits, c) } else { c };
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(known_mark, bits_mark, cmp_mark, alt_mark));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    /// [PR #1026 / vodka-rdna@1d86ea3e] Repeated-branch threading for AMD `amdxc64.dll`:
    /// a block of joins and at most a compare of one of them with an integer constant, its
    /// branch's condition, is passed by on each way in whose joined constant decides the
    /// branch: that way goes straight to the side taken, only where it lets [`FACTS`] fold
    /// a test made again below the side not taken. Exact: the side taken has no joins and
    /// the block's values are read nowhere except below the side not taken.
    fn thread(&mut self) -> bool {
        if self.blocks.len() < 2 {
            return false;
        }
        let tree = self.dominator_tree();
        let mut number = vec![usize::MAX; self.blocks.len()];
        for (k, &b) in tree.order.iter().enumerate() {
            number[b] = k;
        }
        let dominates = |a: usize, mut x: usize| loop {
            if x == a {
                return true;
            }
            if x == 0 || number[x] == usize::MAX {
                return false;
            }
            x = tree.idom[x];
        };
        let terms: Vec<Option<Term>> = self.blocks.iter().map(|blk| blk.term).collect();
        let said = |x: usize, touched: &[bool]| {
            let mut held = Vec::new();
            let mut y = x;
            while number[y] != usize::MAX {
                if touched[y] {
                    return None;
                }
                if let [p] = tree.preds[y][..]
                    && let Some(Term::CondBr(c, t, f)) = terms[p]
                    && t != f
                {
                    if touched[p] {
                        return None;
                    }
                    held.push((c, y == t));
                }
                if y == 0 {
                    break;
                }
                y = tree.idom[y];
            }
            Some(held)
        };
        let mut branches: HashMap<V, Vec<usize>> = HashMap::new();
        let mut readers: HashMap<u32, Vec<usize>> = HashMap::new();
        for &b in &tree.order {
            let blk = &self.blocks[b];
            for &i in &blk.phis {
                if let Op::Phi(incoming) = &self.insts[i as usize].op {
                    for &(v, from) in incoming {
                        if let V::Inst(x) = v {
                            readers.entry(x).or_default().push(from);
                        }
                    }
                }
            }
            for &i in &blk.body {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(x) = v {
                        readers.entry(x).or_default().push(b);
                    }
                });
            }
            if let Some(Term::CondBr(c, t, f)) = blk.term
                && t != f
            {
                branches.entry(c).or_default().push(b);
                if let V::Inst(x) = c {
                    readers.entry(x).or_default().push(b);
                }
            }
        }
        let mut touched = vec![false; self.blocks.len()];
        let mut changed = false;
        for &b in &tree.order {
            let Some(Term::CondBr(V::Inst(ci), t, f)) = self.blocks[b].term else {
                continue;
            };
            if t == f || t == b || f == b || touched[b] || touched[t] || touched[f] {
                continue;
            }
            let phis = &self.blocks[b].phis;
            let (join, cmp) = match (&self.blocks[b].body[..], &self.insts[ci as usize].op) {
                ([], _) if phis.contains(&ci) => (ci, None),
                ([only], &Op::Cmp(p, x, y))
                    if *only == ci && (pred::EQ..=pred::SLE).contains(&p) =>
                {
                    match (x, y) {
                        (V::Inst(j), k) if phis.contains(&j) && self.int_k(k).is_some() => {
                            (j, Some((p, k, false)))
                        }
                        (k, V::Inst(j)) if phis.contains(&j) && self.int_k(k).is_some() => {
                            (j, Some((p, k, true)))
                        }
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let Op::Phi(incoming) = &self.insts[join as usize].op else {
                continue;
            };
            let mut moved: Vec<usize> = Vec::new();
            let mut sides = None;
            for &(v, from) in incoming {
                let Some((bits, x)) = self.int_k(v) else {
                    continue;
                };
                let holds = match cmp {
                    None => x != 0,
                    Some((p, k, swapped)) => {
                        let (_, y) = self.int_k(k).expect("a constant");
                        let (l, r) = if swapped { (y, x) } else { (x, y) };
                        let (sl, sr) = (signed(bits, l), signed(bits, r));
                        match p {
                            pred::EQ => l == r,
                            pred::NE => l != r,
                            pred::IUGT => l > r,
                            pred::IUGE => l >= r,
                            pred::IULT => l < r,
                            pred::IULE => l <= r,
                            pred::SGT => sl > sr,
                            pred::SGE => sl >= sr,
                            pred::SLT => sl < sr,
                            _ => sl <= sr,
                        }
                    }
                };
                let these = if holds { (t, f) } else { (f, t) };
                if from == b || touched[from] || *sides.get_or_insert(these) != these {
                    moved.clear();
                    break;
                }
                if !moved.contains(&from) {
                    moved.push(from);
                }
            }
            let Some((side, other)) = sides else { continue };
            let left: Vec<usize> = tree.preds[b]
                .iter()
                .copied()
                .filter(|p| !moved.contains(p))
                .collect();
            if moved.is_empty()
                || left.is_empty()
                || !self.blocks[side].phis.is_empty()
                || tree.preds[other][..] != [b]
            {
                continue;
            }
            let own = phis.iter().copied().chain(std::iter::once(ci));
            if !own.into_iter().all(|i| {
                readers
                    .get(&i)
                    .is_none_or(|rs| rs.iter().all(|&r| r == b || dominates(other, r)))
            }) {
                continue;
            }
            let mut above = left[0];
            for &p in &left[1..] {
                let (mut x, mut y) = (above, p);
                while x != y {
                    while number[x] > number[y] {
                        x = tree.idom[x];
                    }
                    while number[y] > number[x] {
                        y = tree.idom[y];
                    }
                }
                above = x;
            }
            let Some(moved_said) = moved
                .iter()
                .map(|&from| said(from, &touched))
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            let again = said(above, &touched).is_some_and(|held| {
                held.into_iter().any(|(c, holds)| {
                    moved_said.iter().all(|s| s.contains(&(c, !holds)))
                        && branches
                            .get(&c)
                            .is_some_and(|bs| bs.iter().any(|&x| dominates(other, x)))
                })
            });
            if !again {
                continue;
            }
            for &from in &moved {
                let to = |s: usize| if s == b { side } else { s };
                self.blocks[from].term = match self.blocks[from].term {
                    Some(Term::Br(s)) => Some(Term::Br(to(s))),
                    Some(Term::CondBr(_, s1, s2)) if to(s1) == to(s2) => Some(Term::Br(to(s1))),
                    Some(Term::CondBr(c, s1, s2)) => Some(Term::CondBr(c, to(s1), to(s2))),
                    term => term,
                };
                touched[from] = true;
            }
            for k in 0..self.blocks[b].phis.len() {
                let p = self.blocks[b].phis[k];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| !moved.contains(&from));
                }
            }
            touched[b] = true;
            touched[side] = true;
            touched[other] = true;
            changed = true;
        }
        changed
    }

    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// [`FOLD`]: retypes `i32` block-entry PHIs that strictly carry float bit
    /// patterns (incoming `bitcast f32 -> i32`, `i32` constants other than sNaN,
    /// `undef`, or peer candidate PHIs) and whose every use is
    /// `bitcast i32 -> f32` (or a peer candidate PHI) directly to `f32`,
    /// eliminating redundant loop-edge bitcasts.
    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| Ty(i as u32))
        else {
            return false;
        };
        let Some(f32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Float)
            .map(|i| Ty(i as u32))
        else {
            return false;
        };

        let mut candidates: HashSet<u32> = HashSet::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    candidates.insert(p);
                }
            }
        }
        if candidates.is_empty() {
            return false;
        }

        let mut non_phi_users: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut phi_consumers: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut bad_phi_term: HashSet<u32> = HashSet::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if let Op::Phi(inc) = &self.insts[p as usize].op {
                    for &(v, _) in inc {
                        if let V::Inst(src) = v
                            && candidates.contains(&src)
                        {
                            phi_consumers.entry(src).or_default().push(p);
                        }
                    }
                }
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && candidates.contains(&src)
                    {
                        non_phi_users.entry(src).or_default().push(id);
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(src), _, _)) = blk.term
                && candidates.contains(&src)
            {
                bad_phi_term.insert(src);
            }
        }

        let is_bitcast_f32_to_i32 = |m: &Self, v: V| -> Option<V> {
            let V::Inst(src) = v else { return None };
            match m.insts[src as usize].op {
                Op::Cast(Cast::Bitcast, f_val) if m.type_of(f_val) == f32t => Some(f_val),
                _ => None,
            }
        };
        let is_bitcast_i32_to_f32 = |m: &Self, uid: u32, pid: u32| -> bool {
            matches!(
                m.insts[uid as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == pid && m.insts[uid as usize].ty == f32t
            )
        };

        candidates.retain(|&p| {
            !bad_phi_term.contains(&p)
                && non_phi_users
                    .get(&p)
                    .is_none_or(|us| us.iter().all(|&u| is_bitcast_i32_to_f32(self, u, p)))
        });

        let prune = |candidates: &mut HashSet<u32>| loop {
            let before = candidates.len();
            let snap = candidates.clone();
            candidates.retain(|&p| {
                let consumers_ok = phi_consumers
                    .get(&p)
                    .is_none_or(|qs| qs.iter().all(|q| snap.contains(q)));
                if !consumers_ok {
                    return false;
                }
                let Op::Phi(inc) = &self.insts[p as usize].op else {
                    return false;
                };
                inc.iter().all(|&(v, _)| match v {
                    V::Inst(src) => snap.contains(&src) || is_bitcast_f32_to_i32(self, v).is_some(),
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => {
                            let b32 = bits as u32;
                            !((b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0)
                        }
                        Const::Undef => true,
                        _ => false,
                    },
                    _ => false,
                })
            });
            if candidates.len() == before {
                break;
            }
        };
        prune(&mut candidates);

        let mut reaches_bitcast: HashSet<u32> = candidates
            .iter()
            .copied()
            .filter(|p| !non_phi_users.get(p).is_none_or(Vec::is_empty))
            .collect();
        loop {
            let before = reaches_bitcast.len();
            for &p in &candidates {
                if !reaches_bitcast.contains(&p)
                    && phi_consumers
                        .get(&p)
                        .is_some_and(|qs| qs.iter().any(|q| reaches_bitcast.contains(q)))
                {
                    reaches_bitcast.insert(p);
                }
            }
            if reaches_bitcast.len() == before {
                break;
            }
        }
        candidates.retain(|p| reaches_bitcast.contains(p));
        prune(&mut candidates);
        if candidates.is_empty() {
            return false;
        }

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        for &p in &candidates {
            if let Some(users) = non_phi_users.get(&p) {
                for &u in users {
                    repl[u as usize] = Some(V::Inst(p));
                }
            }
        }
        let mut new_phis: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(candidates.len());
        let mut cand_list: Vec<u32> = candidates.iter().copied().collect();
        cand_list.sort_unstable();
        for p in cand_list {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else {
                continue;
            };
            let mut next_inc = Vec::with_capacity(inc.len());
            for (v, pred_blk) in inc {
                let mapped = match v {
                    V::Inst(src) if candidates.contains(&src) => V::Inst(src),
                    V::Inst(src) => match self.insts[src as usize].op {
                        Op::Cast(Cast::Bitcast, f_val) => resolve(&repl, f_val),
                        _ => unreachable!(),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => self.f32(bits as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                next_inc.push((mapped, pred_blk));
            }
            new_phis.push((p, next_inc));
        }
        for (p, next_inc) in new_phis {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(next_inc);
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&id| repl[id as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// If `v` is `xor i1 x, true` (or `xor i1 true, x`), returns `Some(x)`.
    fn bool_not(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        let Op::Bin(Bin::Xor, x, y) = self.insts[id as usize].op else { return None };
        if self.int_k(y).is_some_and(|(b, k)| b == 1 && k == 1) {
            Some(x)
        } else if self.int_k(x).is_some_and(|(b, k)| b == 1 && k == 1) {
            Some(y)
        } else {
            None
        }
    }

    /// A branch on the negation of a condition goes on the condition, its two
    /// ways exchanged: `br (xor c, true), a, b` -> `br c, b, a`. Fixes AMD
    /// `amdxc64` miscompilation of negated branch conditions in shadow tile
    /// classifiers and volumetric passes (`iceboerg00/larp-amd` `5414ec2`,
    /// `vodka-rdna` `6b35050b`).
    fn branch_on_plain_conditions(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(mut c, mut t, mut f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            let mut plain = false;
            while let Some(x) = self.bool_not(c) {
                c = x;
                std::mem::swap(&mut t, &mut f);
                plain = true;
            }
            if plain {
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
                changed = true;
            }
        }
        changed
    }

    /// Simplifies the CFG in place by folding identical-target conditional
    /// branches (`CondBr(_, t, t)` -> `Br(t)`), threading empty phi-free
    /// trampolines into phi-free targets, and coalescing single-predecessor
    /// unconditional chains (`a: Br(b)` into `a`).
    fn simplify_cfg(&mut self) -> bool {
        let n = self.blocks.len();
        if n <= 1 {
            return false;
        }
        let mut reached = self.reached();
        let mut pred_count = vec![0usize; n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                pred_count[s] += 1;
            }
        }
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            // 1. Fold `CondBr(_, t, t)` -> `Br(t)` when every phi in `t`
            // agrees on a single incoming value for `b`.
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &p in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut vals = incoming
                        .iter()
                        .filter(|&&(_, from)| from == b)
                        .map(|&(v, _)| resolve(&repl, v));
                    if let Some(first) = vals.next()
                        && !vals.all(|v| v == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, from)| {
                            if from == b {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            // 2. Coalesce single-predecessor unconditional fallthrough `a -> b`.
            for a in 0..n {
                if !reached[a] {
                    continue;
                }
                while let Some(Term::Br(b)) = self.blocks[a].term {
                    if b == 0 || b == a || pred_count[b] != 1 {
                        break;
                    }
                    let mut phi_vals: Vec<(u32, V)> = Vec::new();
                    let mut ok = true;
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            ok = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, from)| from == a)
                            .map(|&(v, _)| resolve(&repl, v));
                        let Some(first) = from_a.next() else {
                            ok = false;
                            break;
                        };
                        if !from_a.all(|v| v == first) {
                            ok = false;
                            break;
                        }
                        if let V::Inst(id) = first
                            && self.blocks[b].phis.contains(&id)
                        {
                            ok = false;
                            break;
                        }
                        phi_vals.push((p, first));
                    }
                    if !ok {
                        break;
                    }
                    for (p, v) in phi_vals {
                        repl[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = std::mem::take(&mut self.blocks[b].body);
                    let b_term = self.blocks[b].term.take();
                    self.blocks[b].phis.clear();
                    self.blocks[a].body.extend(b_body);
                    self.blocks[a].term = b_term;
                    reached[b] = false;
                    pred_count[b] = 0;

                    let succs = successors(b_term);
                    for (idx, &s) in succs.iter().enumerate() {
                        if succs[..idx].contains(&s) {
                            continue;
                        }
                        for &q in &self.blocks[s].phis {
                            if let Op::Phi(incoming) = &mut self.insts[q as usize].op {
                                for (_, from) in incoming.iter_mut() {
                                    if *from == b {
                                        *from = a;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            // 3. Thread jumps through empty phi-free trampolines (`e: Br(t)`)
            // into phi-free targets `t` (`e != 0`, `t != e`).
            for e in 1..n {
                if !reached[e] {
                    continue;
                }
                if !self.blocks[e].phis.is_empty() || !self.blocks[e].body.is_empty() {
                    continue;
                }
                let Some(Term::Br(t)) = self.blocks[e].term else {
                    continue;
                };
                if t == e || !self.blocks[t].phis.is_empty() {
                    continue;
                }
                for p in 0..n {
                    if !reached[p] || p == e {
                        continue;
                    }
                    match self.blocks[p].term {
                        Some(Term::Br(dst)) if dst == e => {
                            self.blocks[p].term = Some(Term::Br(t));
                            pred_count[e] -= 1;
                            pred_count[t] += 1;
                        }
                        Some(Term::CondBr(c, mut a, mut b)) if a == e || b == e => {
                            if a == e {
                                a = t;
                                pred_count[e] -= 1;
                                pred_count[t] += 1;
                            }
                            if b == e {
                                b = t;
                                pred_count[e] -= 1;
                                pred_count[t] += 1;
                            }
                            self.blocks[p].term = Some(Term::CondBr(c, a, b));
                        }
                        _ => {}
                    }
                }
                debug_assert_eq!(pred_count[e], 0);
                reached[e] = false;
                self.blocks[e].term = None;
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                    self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for (b, blk) in blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }

        any_changed
    }

    /// Whether instruction `i` must stay whatever reads it.
    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// Removes dead instructions and phis from reachable blocks and empties
    /// unreachable blocks (leaving function/table cleanup to [`Self::drop_dead`]).
    fn drop_dead_insts(&mut self) {
        let effects = self.effects();
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(&effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
    }

    /// [`DEAD`]: keeps the instructions with an effect, the branch
    /// conditions, and what they read, transitively; the rest leave their
    /// blocks. Blocks no branch reaches are emptied (they are not written).
    fn drop_dead(&mut self) {
        self.drop_dead_insts();
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        let half = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Half;
        let mut call_kind = Vec::with_capacity(self.funcs.len());
        let mut annotate_id = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let full = f.name.as_str();
            if full == "dx.op.annotateHandle" {
                annotate_id = Some(idx as u32);
            }
            let name = full.strip_prefix("dx.op.").unwrap_or(full);
            let kind = if name.starts_with("wave") || name.starts_with("quad") {
                UsageCall::Wave
            } else if name == "createHandleFromHeap" {
                UsageCall::Heap
            } else if name.starts_with("atomic") && name.ends_with(".i64") {
                UsageCall::Atomic64
            } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                UsageCall::TypedLoad
            } else {
                UsageCall::Other
            };
            call_kind.push(kind);
        }
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let target = annotate_id?;
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if *f != target {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                u.native_low_precision |= half(inst.ty);
                for_each_operand(&inst.op, |v| {
                    let ty = self.type_of(v);
                    u.int64 |= wide(ty);
                    u.native_low_precision |= half(ty);
                });
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match call_kind[*f as usize] {
                    UsageCall::Wave => u.wave_ops = true,
                    UsageCall::Heap => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    UsageCall::Atomic64 => u.atomic64 = true,
                    UsageCall::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    UsageCall::Other => {}
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // Instructions that left their block keep a stale number: nothing
        // reads them again.
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && used[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn barrier_modes(&self) -> Vec<u64> {
        let mut modes = Vec::new();
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && let Some(mode) = self.barrier_mode(*f, args)
                {
                    modes.push(mode);
                }
            }
        }
        modes
    }

    #[cfg(test)]
    pub(crate) fn block_barrier_modes(&self, block: usize) -> Vec<u64> {
        let mut modes = Vec::new();
        for &i in &self.blocks[block].body {
            if let Op::Call(f, args) = &self.insts[i as usize].op
                && let Some(mode) = self.barrier_mode(*f, args)
            {
                modes.push(mode);
            }
        }
        modes
    }
}

#[cfg(test)]
mod barrier_opt_tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn emit_barrier(s: &mut Shader, b: usize, mode: u32) {
        let m = s.m.i32(mode);
        let void = s.t.void;
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m]);
    }

    #[test]
    fn adj_covered_barrier_dropped_and_stronger_kept() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let a = s.m.i32(3);
        let c = s.m.i32(5);
        emit_barrier(&mut s, b, 11); // group + UAV + TGSM
        let _sum = s.m.bin(b, Bin::Add, a, c);
        emit_barrier(&mut s, b, 9); // covered by 11 across pure ALU -> drop
        emit_barrier(&mut s, b, 15); // adds device bit 4 (not covered by 11) -> keep
        s.m.terminate(b, Term::Ret);
        s.m.optimise(BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![11, 15]);
    }

    #[test]
    fn rar_lds_middle_barrier_dropped_and_intervening_store_kept() {
        // Positive: B(9) -> LDS load -> B(9) -> LDS load -> B(9) -> store -> Ret
        // Middle B(9) is RAR and dropped; trailing B(9) is followed by LDS store so kept.
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let b = s.entry;
        let lds = s.lds();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let p0 = s.m.element(b, lds, zero);
        let p1 = s.m.element(b, lds, one);
        s.m.store(b, p0, one);
        emit_barrier(&mut s, b, 9);
        let x = s.m.load(b, p0);
        emit_barrier(&mut s, b, 9); // RAR middle -> drop
        let y = s.m.load(b, p1);
        let sum = s.m.bin(b, Bin::Add, x, y);
        emit_barrier(&mut s, b, 9); // WAR before store -> keep
        s.m.store(b, p0, sum);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![9, 9]);

        // Negative: B(9) -> LDS load -> LDS store -> B(9) -> LDS load -> Ret
        // Store between reads makes second B(9) a live RAW sync -> both must stay.
        let mut neg = Shader::new(false);
        neg.lds_dwords = 4;
        let b = neg.entry;
        let lds = neg.lds();
        let zero = neg.m.i32(0);
        let one = neg.m.i32(1);
        let p0 = neg.m.element(b, lds, zero);
        let p1 = neg.m.element(b, lds, one);
        emit_barrier(&mut neg, b, 9);
        let x = neg.m.load(b, p0);
        neg.m.store(b, p1, x);
        emit_barrier(&mut neg, b, 9); // live RAW -> must keep
        let _y = neg.m.load(b, p1);
        neg.m.terminate(b, Term::Ret);
        neg.m.optimise(BARRIERS);
        assert_eq!(neg.m.barrier_modes(), vec![9, 9]);
    }

    #[test]
    fn dead_trailing_tgsm_barrier_dropped_while_uav_and_fence_only_kept() {
        // Positive: trailing B(9) before Ret with no subsequent LDS read/write is dropped.
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let b = s.entry;
        let lds = s.lds();
        let zero = s.m.i32(0);
        let p0 = s.m.element(b, lds, zero);
        s.m.store(b, p0, zero);
        emit_barrier(&mut s, b, 9); // live before load
        let v = s.m.load(b, p0);
        emit_barrier(&mut s, b, 9); // dead tail before Ret -> drop
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, v, undef, undef, undef, mask, align]);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![9]);

        // Negative 1: trailing B(11) has UAV fence bit 2 -> must stay.
        let mut uav_b = Shader::new(false);
        let b = uav_b.entry;
        emit_barrier(&mut uav_b, b, 11);
        uav_b.m.terminate(b, Term::Ret);
        uav_b.m.optimise(BARRIERS);
        assert_eq!(uav_b.m.barrier_modes(), vec![11]);

        // Negative 2: trailing B(8) is fence-only (no group sync bit 0) -> must stay.
        let mut fence_only = Shader::new(false);
        let b = fence_only.entry;
        emit_barrier(&mut fence_only, b, 8);
        fence_only.m.terminate(b, Term::Ret);
        fence_only.m.optimise(BARRIERS);
        assert_eq!(fence_only.m.barrier_modes(), vec![8]);
    }

    #[test]
    fn mixed_barrier_modes_across_loop_backedge_preserve_fences() {
        // Multi-block loop with a back-edge (entry -> header -> latch -> header, header -> exit)
        // exercising mixed barrier mode bits:
        //   1 = group sync, 2 = UAV group fence, 4 = device/global fence, 8 = TGSM fence.
        // Under full ALL | BARRIERS:
        // - header's leading B(11) must not be absorbed by entry's B(15) across the loop header.
        // - header's middle B(11) between LDS loads has UAV bit 2, so it must not be dropped as RAR.
        // - header's intra-block TGSM-only B(9) bounded by B(11)..B(13) is the only barrier dropped there.
        // - latch's device fence-only B(4), B(11), and TailBeforeRet B(9) before the back-edge
        //   must all stay (back-edge != Term::Ret).
        // - exit's UAV B(11) and device B(13) before Term::Ret must stay while trailing B(9) drops.
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let entry = s.entry;
        let header = s.m.new_block();
        let latch = s.m.new_block();
        let exit = s.m.new_block();

        let lds = s.lds();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let four = s.m.i32(4);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        let i32t = s.t.i32;

        let p0 = s.m.element(entry, lds, zero);
        let p1 = s.m.element(entry, lds, one);
        let uav = s.root_uav_handle(0);
        let limit = s.op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero]);
        s.m.store(entry, p0, zero);
        emit_barrier(&mut s, entry, 15);
        s.m.terminate(entry, Term::Br(header));

        let iter = s.m.phi(header, i32t);
        emit_barrier(&mut s, header, 11);
        let x = s.m.load(header, p0);
        emit_barrier(&mut s, header, 11);
        let y = s.m.load(header, p1);
        emit_barrier(&mut s, header, 9);
        let z = s.m.load(header, p0);
        emit_barrier(&mut s, header, 13);
        let cond = s.m.cmp(header, pred::IULT, iter, limit);
        s.m.terminate(header, Term::CondBr(cond, latch, exit));

        let xy = s.m.bin(latch, Bin::Add, x, y);
        let sum = s.m.bin(latch, Bin::Add, xy, z);
        s.op(latch, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, sum, undef, undef, undef, mask, align]);
        emit_barrier(&mut s, latch, 4);
        s.m.store(latch, p0, sum);
        emit_barrier(&mut s, latch, 11);
        let a = s.m.load(latch, p0);
        emit_barrier(&mut s, latch, 9);
        let b_val = s.m.load(latch, p1);
        let out2 = s.m.bin(latch, Bin::Add, a, b_val);
        s.op(latch, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, four, undef, out2, undef, undef, undef, mask, align]);
        let next = s.m.bin(latch, Bin::Add, iter, one);
        s.m.terminate(latch, Term::Br(header));
        s.m.set_phi(iter, vec![(zero, entry), (next, latch)]);

        let out = s.m.bin(exit, Bin::Add, x, y);
        s.op(exit, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, out, undef, undef, undef, mask, align]);
        emit_barrier(&mut s, exit, 11);
        emit_barrier(&mut s, exit, 13);
        emit_barrier(&mut s, exit, 9);
        s.m.terminate(exit, Term::Ret);

        s.m.optimise(ALL | BARRIERS);
        assert_eq!(s.m.block_barrier_modes(entry), vec![15]);
        assert_eq!(s.m.block_barrier_modes(header), vec![11, 11, 13]);
        assert_eq!(s.m.block_barrier_modes(latch), vec![4, 11, 9]);
        assert_eq!(s.m.block_barrier_modes(exit), vec![11, 13]);

        // Direct back-edge dead-tail negative check: trailing B(9) before a back-edge CondBr
        // must stay (it synchronizes LDS writes for the next loop iteration), and post-loop
        // device fence B(13) before Term::Ret must stay.
        let mut tail_loop = Shader::new(false);
        tail_loop.lds_dwords = 4;
        let t_entry = tail_loop.entry;
        let t_loop = tail_loop.m.new_block();
        let t_exit = tail_loop.m.new_block();
        let t_lds = tail_loop.lds();
        let t_zero = tail_loop.m.i32(0);
        let t_one = tail_loop.m.i32(1);
        let t_undef = tail_loop.m.undef(tail_loop.t.i32);
        let t_mask = tail_loop.m.i8(1);
        let t_align = tail_loop.m.i32(4);
        let t_void = tail_loop.t.void;
        let t_i32 = tail_loop.t.i32;
        let t_p0 = tail_loop.m.element(t_entry, t_lds, t_zero);
        let t_uav = tail_loop.root_uav_handle(0);
        let t_limit = tail_loop.op(t_entry, "threadIdInGroup.i32", Attr::ReadNone, t_i32, 95, &[t_zero]);
        tail_loop.m.store(t_entry, t_p0, t_zero);
        tail_loop.m.terminate(t_entry, Term::Br(t_loop));

        let t_iter = tail_loop.m.phi(t_loop, t_i32);
        let t_v = tail_loop.m.load(t_loop, t_p0);
        let t_next = tail_loop.m.bin(t_loop, Bin::Add, t_iter, t_one);
        let t_sum = tail_loop.m.bin(t_loop, Bin::Add, t_v, t_next);
        tail_loop.m.store(t_loop, t_p0, t_sum);
        emit_barrier(&mut tail_loop, t_loop, 9);
        let t_cond = tail_loop.m.cmp(t_loop, pred::IULT, t_next, t_limit);
        tail_loop.m.terminate(t_loop, Term::CondBr(t_cond, t_loop, t_exit));
        tail_loop.m.set_phi(t_iter, vec![(t_zero, t_entry), (t_next, t_loop)]);

        let t_final = tail_loop.m.load(t_exit, t_p0);
        tail_loop.op(t_exit, "rawBufferStore.i32", Attr::NoUnwind, t_void, 140, &[t_uav, t_zero, t_undef, t_final, t_undef, t_undef, t_undef, t_mask, t_align]);
        emit_barrier(&mut tail_loop, t_exit, 13);
        tail_loop.m.terminate(t_exit, Term::Ret);

        tail_loop.m.optimise(ALL | BARRIERS);
        assert_eq!(tail_loop.m.block_barrier_modes(t_loop), vec![9]);
        assert_eq!(tail_loop.m.block_barrier_modes(t_exit), vec![13]);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    enum RefKey {
        Bin(u8, V, V),
        Cast(u8, Ty, V),
        Cmp(u8, V, V),
        Select(V, V, V),
        Extract(V, u32),
        Call(u32, Vec<V>),
        Gep(Ty, V, Vec<V>),
        Load(V),
    }

    fn ref_key(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<RefKey> {
        let inst = &insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
                let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                RefKey::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => {
                let (cp, ca, cb) = canonical_cmp(*p, *a, *b);
                RefKey::Cmp(cp, ca, cb)
            }
            Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
            Op::Extract(a, n) => RefKey::Extract(*a, *n),
            Op::Call(f, args) => RefKey::Call(*f, args.clone()),
            Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => RefKey::Load(*p),
            _ => return None,
        })
    }

    #[test]
    fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
        let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
        let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));

        // Build a diverse pool of instructions covering all 8 keyable Op variants
        // (including commutative int vs non-commutative float Bin, duplicate Calls/Geps)
        // plus unkeyable Phi/Store.
        let mut insts = Vec::new();
        let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
        for round in 0..3 {
            for &a in &vals {
                for &b in &vals {
                    // Commutative int Add (reversed on round 1 -> must collide!)
                    let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y) });
                    // Non-commutative float Add (reversed -> must NOT collide when a != b!)
                    insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y) });
                    // Non-commutative int Sub
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y) });
                }
            }
            for k in 0..16u32 {
                insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
                insts.push(Inst { ty: i1t, op: Op::Cmp(pred::EQ, vals[(k % 6) as usize], vals[((k + 1) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
                insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
            }
            insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
            insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
        }

        let mut set = InstSet::default();
        let mut ref_map: HashMap<RefKey, V> = HashMap::new();
        let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..2_000 {
            let action = next() % 10;
            if action == 0 && !active.is_empty() && step % 37 == 0 {
                set.clear();
                ref_map.clear();
                active.clear();
                assert_eq!(set.len, 0);
            } else if action < 4 && !active.is_empty() {
                // Remove from arbitrary position to exercise backward-shift across wrap boundaries.
                let pos = (next() as usize) % active.len();
                let (hash, idx, key) = active.swap_remove(pos);
                set.remove(hash, idx);
                let removed = ref_map.remove(&key);
                assert_eq!(removed, Some(V::Inst(idx)));
                assert_eq!(set.len, ref_map.len());
            } else {
                let idx = (next() as usize % insts.len()) as u32;
                let rk = ref_key(&insts, &types, idx);
                match (set.get_or_insert(&insts, &types, idx), rk) {
                    (Lookup::Unkeyable, None) => {}
                    (Lookup::Hit(got), Some(key)) => {
                        assert_eq!(ref_map.get(&key).copied(), Some(got));
                    }
                    (Lookup::Inserted(hash), Some(key)) => {
                        assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                        active.push((hash, idx, key));
                    }
                    other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
                }
                assert_eq!(set.len, ref_map.len());
            }
        }
        // Drain everything in reverse (LIFO dominator-tree pattern).
        while let Some((hash, idx, key)) = active.pop() {
            set.remove(hash, idx);
            assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
        }
        assert_eq!(set.len, 0);
        assert!(ref_map.is_empty());
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        // Unused function + unused constant table to exercise DEAD cleanup.
        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        // Entry: fixed loads, ALU, branch facts (And / Cmp).
        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        // Duplicate phis in join block -> REUSE deduplicates them.
        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        // Constant branch on some seeds to exercise prune().
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        // Loop with induction phi + invariant table read.
        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn optimise_usage_and_write_are_deterministic_across_random_modules() {
        for seed in 0..50u64 {
            let mut m1 = build_random_module(seed);
            let mut m2 = build_random_module(seed);
            m1.optimise(ALL);
            m2.optimise(ALL);
            assert_eq!(m1.usage(), m2.usage());
            m1.single_latches();
            m2.single_latches();
            let b1 = m1.write();
            let b2 = m2.write();
            assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
            assert!(b1.starts_with(b"BC\xC0\xDE"));
            // Unused helper function & unused constant table must be dropped.
            assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
            assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
        }
    }

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    struct Diamond {
        k: Kit,
        x: V,
        y: V,
        then: usize,
        other: usize,
    }

    fn diamond() -> Diamond {
        let mut k = kit();
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, one]);
        let y = k.m.call(k.b, k.reads, vec![two, two]);
        let c = k.m.cmp(k.b, pred::IULT, x, y);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, other));
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        Diamond {
            k,
            x,
            y,
            then,
            other,
        }
    }

    fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn select_operands(m: &Module, v: V) -> Option<(V, V, V)> {
        let V::Inst(i) = v else { return None };
        match m.insts.get(i as usize)?.op {
            Op::Select(c, t, f) => Some((c, t, f)),
            _ => None,
        }
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn benchmark_bitcode_opt_and_write() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1) Print combined digest of 50 seeded modules (for cross-branch bit-exact checks).
        let mut digest = blake3::Hasher::new();
        for seed in 0..50u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let u = m.usage();
            m.single_latches();
            let bytes = m.write();
            digest.update(&[
                u8::from(u.wave_ops),
                u8::from(u.int64),
                u8::from(u.typed_uav_loads),
                u8::from(u.heap_views),
                u8::from(u.heap_samplers),
                u8::from(u.atomic64),
            ]);
            digest.update(&(bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
        }
        println!("50-module blake3={}", digest.finalize().to_hex());

        // 2) Benchmark building + optimising + writing 2,000 complex modules.
        let t0 = Instant::now();
        let mut total_bytes = 0usize;
        for seed in 0..2_000u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let _ = black_box(m.usage());
            m.single_latches();
            total_bytes += black_box(m.write()).len();
        }
        let elapsed_mod = t0.elapsed();

        // 3) Benchmark large single-shader lowering + opt + write (200 shaders × 400 loop steps).
        let mut big_digest = blake3::Hasher::new();
        let t1 = Instant::now();
        let mut big_bytes = 0usize;
        for k in 0..200u32 {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let h_srv = s.root_srv_handle(0);
            let h_uav = s.root_uav_handle(1);
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let four = s.m.i32(4);
            let mut acc = s.m.i32(k);
            for step in 0..400u32 {
                let off = s.m.i32((step % 32) * 4);
                let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
                let v0 = s.m.extract(b, r, 0);
                let v1 = s.m.extract(b, r, 1);
                let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let sum = s.m.bin(b, Bin::Add, m0, m1);
                acc = s.m.bin(b, Bin::Xor, acc, sum);
            }
            let out_off = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
            s.m.terminate(b, Term::Ret);
            let dxil = black_box(s.finish());
            if k < 4 {
                big_digest.update(&dxil);
            }
            big_bytes += dxil.len();
        }
        let elapsed_big = t1.elapsed();
        println!("large-shader blake3={}", big_digest.finalize().to_hex());

        println!(
            "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
            elapsed_mod.as_secs_f64() * 1e3
        );
        println!(
            "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
            elapsed_big.as_secs_f64() * 1e3
        );
    }

    #[test]
    fn canonical_facts_propagate_flipped_comparisons() {
        let Diamond {
            k: Kit { mut m, writes, .. },
            x,
            y,
            then,
            other,
        } = diamond();
        // Entry branches on `x <u y`.
        // In `then`: `y >u x` is true, `y <=u x` is false.
        let flipped_true = m.cmp(then, pred::IUGT, y, x);
        let flipped_false = m.cmp(then, pred::IULE, y, x);
        let s1 = m.select(then, flipped_true, x, y);
        let s2 = m.select(then, flipped_false, x, y);
        m.call(then, writes, vec![s1, s2]);
        // In `other`: `y <=u x` is true, `y >u x` is false.
        let o1 = m.cmp(other, pred::IULE, y, x);
        let o2 = m.cmp(other, pred::IUGT, y, x);
        let s3 = m.select(other, o1, x, y);
        let s4 = m.select(other, o2, x, y);
        m.call(other, writes, vec![s3, s4]);
        m.optimise(FOLD | FACTS | DEAD);
        assert_eq!(stores(&m, then), [[x, y]]);
        assert_eq!(stores(&m, other), [[x, y]]);
        m.write();
    }

    #[test]
    fn guarded_demand_unwraps_chains_conjunctions_and_bitcast_selects() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (z, k1, k2, k3, k4, k5, k6, k7) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(5),
            m.i32(6),
            m.i32(7),
        );
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let r2 = m.call(b, reads, vec![z, k3]);
        let old1 = m.call(b, reads, vec![z, k4]);
        let old2 = m.call(b, reads, vec![z, k5]);
        let x1 = m.call(b, reads, vec![z, k6]);
        let x2 = m.call(b, reads, vec![z, k7]);

        let c0 = m.cmp(b, pred::NE, r0, z);
        let c1 = m.cmp(b, pred::NE, r1, z);
        let c2 = m.cmp(b, pred::NE, r2, z);
        let vcc = m.cmp(b, pred::IUGT, x1, x2);
        let g1 = m.bin(b, Bin::And, c0, c1);
        let g2_tail = m.bin(b, Bin::And, c1, c2);
        let g2 = m.bin(b, Bin::And, c0, g2_tail);

        let f1 = m.cast(b, Cast::Bitcast, x1, f32t);
        let f2 = m.cast(b, Cast::Bitcast, x2, f32t);
        let f1_i = m.cast(b, Cast::Bitcast, f1, i32t);
        let s1 = m.select(b, g1, f1_i, old1);

        let s1_f = m.cast(b, Cast::Bitcast, s1, f32t);
        let sum = m.bin(b, Bin::Add, s1_f, f2);
        let sum_i = m.cast(b, Cast::Bitcast, sum, i32t);
        let one_f_bits = m.i32(1.0f32.to_bits());
        let cnd = m.select(b, vcc, sum_i, one_f_bits);
        let cnd_f = m.cast(b, Cast::Bitcast, cnd, f32t);
        let prod = m.bin(b, Bin::Mul, cnd_f, f2);
        let prod_i = m.cast(b, Cast::Bitcast, prod, i32t);
        let out = m.select(b, g2, prod_i, old2);

        m.call(b, writes, vec![out, z]);
        m.terminate(b, Term::Ret);

        m.optimise(FOLD | REUSE | DEAD);
        let selects: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .copied()
            .collect();
        let bitcasts = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Cast(Cast::Bitcast, _)))
            .count();
        assert_eq!(selects.len(), 2, "expected 2 selects, got {}", selects.len());
        assert!(
            selects.iter().any(|&i| m.insts[i as usize].ty == f32t),
            "bitcast(select(vcc, bitcast(sum), 0x3f800000)) should fold to f32 select"
        );
        assert_eq!(bitcasts, 3, "expected 3 bitcasts, got {bitcasts}");
        m.write();
    }

    #[test]
    fn guard_facts_keep_true_arm_guard_after_false_arm_use() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (z, k1, k2, k3, k4, k5, k6, k7) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(5),
            m.i32(6),
            m.i32(7),
        );
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let a = m.call(b, reads, vec![z, k3]);
        let oa = m.call(b, reads, vec![z, k4]);
        let old = m.call(b, reads, vec![z, k5]);
        let y = m.call(b, reads, vec![z, k6]);
        let g0 = m.cmp(b, pred::NE, r0, z);
        let g1 = m.cmp(b, pred::NE, r1, z);
        let inner = m.select(b, g0, a, oa);
        let x = m.bin(b, Bin::Add, inner, k7);
        let s0 = m.select(b, g0, x, old);
        let s1 = m.select(b, g1, y, s0);
        m.call(b, writes, vec![s0, z]);
        m.call(b, writes, vec![s1, k1]);
        m.terminate(b, Term::Ret);
        m.optimise(FOLD | REUSE | DEAD);
        m.write();
        let selects = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 2, "monotone demand must unwrap inner select, leaving 2");
        assert!(select_operands(&m, inner).is_some());
    }

    #[test]
    fn guarded_demand_negative_controls_preserve_traps_lanes_reads_and_narrowed_false_arm() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let i32t = m.int(32);
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let wave_sum = m.function("dx.op.waveActiveAllOp.i32", fty, Some(Attr::NoUnwind), false);

        let (z, k1, k2, k3, k4) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3), m.i32(4));
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let d = m.call(b, reads, vec![z, k3]);
        let old = m.call(b, reads, vec![z, k4]);
        let g1 = m.cmp(b, pred::NE, r0, z);
        let c2 = m.cmp(b, pred::NE, r1, z);
        let g2 = m.bin(b, Bin::And, g1, c2);

        // 1. Trapping integer UDiv: must NOT unwrap guarded divisor.
        let safe_div = m.select(b, g1, d, k1);
        let q = m.bin(b, Bin::UDiv, r1, safe_div);
        let out_div = m.select(b, g1, q, old);

        // 2. Cross-lane wave op: must NOT unwrap operand under `g1`.
        let lane_in = m.select(b, g1, d, z);
        let wsum = m.call(b, wave_sum, vec![k1, lane_in]);
        let out_wave = m.select(b, g1, wsum, old);

        // 3. Memory read (`Effect::Reads`): must NOT unwrap address/index under `g1`.
        let safe_idx = m.select(b, g1, d, k2);
        let loaded = m.call(b, reads, vec![safe_idx, k1]);
        let out_load = m.select(b, g1, loaded, old);

        // 4. False arm of narrowed guard `g2 = g1 & c2`: `g2 == false` does NOT
        //    imply `g1 == false`.
        let outer_g1 = m.select(b, g1, d, old);
        let out_narrow_f = m.select(b, g2, r1, outer_g1);

        let s1 = m.bin(b, Bin::Add, out_div, out_wave);
        let s2 = m.bin(b, Bin::Add, out_load, out_narrow_f);
        let total = m.bin(b, Bin::Add, s1, s2);
        m.call(b, writes, vec![total, z]);
        m.terminate(b, Term::Ret);

        m.optimise(FOLD | REUSE | DEAD);
        let selects = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 8, "all 8 negative-control selects must remain intact");
        m.write();
    }

    #[test]
    fn guarded_demand_crossing_max_set_stays_sound_and_conservative() {
        for true_arm in [true, false] {
            let Kit {
                mut m,
                b,
                reads,
                writes,
            } = kit();
            let z = m.i32(0);
            let preds: Vec<V> = (1..=10)
                .map(|k| {
                    let kk = m.i32(k);
                    let r = m.call(b, reads, vec![z, kk]);
                    m.cmp(b, pred::NE, r, z)
                })
                .collect();
            let (k20, k21, k22, k23) = (m.i32(20), m.i32(21), m.i32(22), m.i32(23));
            let a_hi = m.call(b, reads, vec![z, k20]);
            let b_hi = m.call(b, reads, vec![z, k21]);
            let c_hi = m.call(b, reads, vec![z, k22]);
            let d_hi = m.call(b, reads, vec![z, k23]);
            let olds: Vec<V> = (30..40)
                .map(|k| {
                    let kk = m.i32(k);
                    m.call(b, reads, vec![z, kk])
                })
                .collect();

            // `preds[0]` fits within `MAX_SET = 8`; `preds[9]` overflows it and must
            // be conservatively dropped rather than folded unsoundly.
            let inner_kept = if true_arm {
                m.select(b, preds[0], a_hi, b_hi)
            } else {
                m.select(b, preds[0], b_hi, a_hi)
            };
            let inner_overflow = if true_arm {
                m.select(b, preds[9], c_hi, d_hi)
            } else {
                m.select(b, preds[9], d_hi, c_hi)
            };
            let leaf = m.bin(b, Bin::Add, inner_kept, inner_overflow);

            let mut cur = leaf;
            for i in (0..10).rev() {
                cur = if true_arm {
                    m.select(b, preds[i], cur, olds[i])
                } else {
                    m.select(b, preds[i], olds[i], cur)
                };
            }
            m.call(b, writes, vec![cur, z]);
            m.terminate(b, Term::Ret);

            m.optimise(FOLD | REUSE | DEAD);
            let selects: Vec<V> = m.blocks[b]
                .body
                .iter()
                .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
                .map(|&i| V::Inst(i))
                .collect();
            assert_eq!(
                selects.len(),
                11,
                "true_arm={true_arm}: 10 outer selects + saturated inner_overflow must remain"
            );
            assert!(
                !selects.contains(&inner_kept),
                "true_arm={true_arm}: predicate within MAX_SET=8 must still unwrap"
            );
            assert!(
                selects.contains(&inner_overflow),
                "true_arm={true_arm}: predicate past MAX_SET=8 must stay conservatively guarded"
            );
            let V::Inst(leaf_id) = leaf else { panic!("leaf must be inst") };
            assert!(
                matches!(
                    m.insts[leaf_id as usize].op,
                    Op::Bin(Bin::Add, x, y) if x == a_hi && y == inner_overflow
                ),
                "true_arm={true_arm}: unwrapped arm must keep a_hi and preserve inner_overflow"
            );
            m.write();
        }
    }

    #[test]
    fn guarded_demand_multiblock_phi_overflow_stays_sound() {
        struct Probes {
            phi1: V,
            unwrapped: [V; 8],
            overflow_kept: [V; 8],
            required_kept: [V; 6],
            over_t8_else: V,
        }

        fn eval_module(m: &Module, slots: &FxHashMap<u32, u32>) -> Vec<(u32, u32)> {
            let mut vals = vec![0u32; m.insts.len()];
            let mut outputs = Vec::new();
            let val_of = |vals: &[u32], v: V| -> u32 {
                match v {
                    V::Const(c) => match m.consts[c as usize].1 {
                        Const::Int(k) => k as u32,
                        _ => panic!("unexpected non-int constant"),
                    },
                    V::Inst(i) => vals[i as usize],
                    _ => panic!("unexpected value kind"),
                }
            };
            let (mut prev, mut cur) = (usize::MAX, 0usize);
            for _ in 0..64 {
                let mut phi_updates = Vec::with_capacity(m.blocks[cur].phis.len());
                for &p in &m.blocks[cur].phis {
                    let Op::Phi(ref inc) = m.insts[p as usize].op else {
                        panic!("expected phi");
                    };
                    let &(v, _) = inc
                        .iter()
                        .find(|&&(_, from)| from == prev)
                        .expect("missing incoming phi edge");
                    phi_updates.push((p, val_of(&vals, v)));
                }
                for (p, v) in phi_updates {
                    vals[p as usize] = v;
                }
                for &i in &m.blocks[cur].body {
                    vals[i as usize] = match &m.insts[i as usize].op {
                        Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                            "dx.op.bufferLoad.i32" => {
                                let slot = val_of(&vals, args[1]);
                                slots.get(&slot).copied().unwrap_or(0)
                            }
                            "dx.op.bufferStore.i32" => {
                                outputs.push((val_of(&vals, args[0]), val_of(&vals, args[1])));
                                0
                            }
                            other => panic!("unexpected call {other}"),
                        },
                        Op::Cmp(p, a, b) => {
                            let (va, vb) = (val_of(&vals, *a), val_of(&vals, *b));
                            match *p {
                                pred::EQ => u32::from(va == vb),
                                pred::NE => u32::from(va != vb),
                                _ => panic!("unexpected cmp {p}"),
                            }
                        }
                        Op::Bin(op, a, b) => {
                            let (va, vb) = (val_of(&vals, *a), val_of(&vals, *b));
                            let raw = match op {
                                Bin::Add => va.wrapping_add(vb),
                                Bin::Xor => va ^ vb,
                                Bin::And => va & vb,
                                Bin::Or => va | vb,
                                _ => panic!("unexpected bin {op:?}"),
                            };
                            if matches!(m.types[m.insts[i as usize].ty.0 as usize], TypeDef::Int(1))
                            {
                                raw & 1
                            } else {
                                raw
                            }
                        }
                        Op::Select(c, t, f) => {
                            if (val_of(&vals, *c) & 1) != 0 {
                                val_of(&vals, *t)
                            } else {
                                val_of(&vals, *f)
                            }
                        }
                        other => panic!("unexpected op {other:?}"),
                    };
                }
                match m.blocks[cur].term.expect("missing block terminator") {
                    Term::Ret => return outputs,
                    Term::Br(dst) => {
                        prev = cur;
                        cur = dst;
                    }
                    Term::CondBr(c, t, f) => {
                        let dst = if (val_of(&vals, c) & 1) != 0 { t } else { f };
                        prev = cur;
                        cur = dst;
                    }
                }
            }
            panic!("evaluation exceeded step bound");
        }

        let build = || -> (Module, Probes) {
            let Kit {
                mut m,
                b: entry,
                reads,
                writes,
            } = kit();
            let i32t = m.int(32);
            let z = m.i32(0);
            let k1 = m.i32(1);

            let load_slot = |m: &mut Module, blk: usize, slot: u32| -> V {
                let s = m.i32(slot);
                m.call(blk, reads, vec![z, s])
            };
            let load_pred = |m: &mut Module, blk: usize, slot: u32| -> V {
                let v = load_slot(m, blk, slot);
                m.cmp(blk, pred::NE, v, z)
            };

            let br0 = load_pred(&mut m, entry, 1);
            let br1 = load_pred(&mut m, entry, 2);
            let br2 = load_pred(&mut m, entry, 3);
            let t: Vec<V> = (0..11).map(|i| load_pred(&mut m, entry, 10 + i)).collect();
            let f: Vec<V> = (0..11).map(|i| load_pred(&mut m, entry, 30 + i)).collect();
            let t_only_then = load_pred(&mut m, entry, 50);
            let t_only_else = load_pred(&mut m, entry, 51);
            let f_only_then = load_pred(&mut m, entry, 52);
            let f_only_else = load_pred(&mut m, entry, 53);
            let t_req = load_pred(&mut m, entry, 54);
            let f_req = load_pred(&mut m, entry, 55);

            let arms: Vec<(V, V)> = (0..22)
                .map(|i| {
                    let a = load_slot(&mut m, entry, 60 + 2 * i);
                    let b = load_slot(&mut m, entry, 61 + 2 * i);
                    (a, b)
                })
                .collect();
            let tag_b2_then = load_slot(&mut m, entry, 110);
            let tag_b2_else = load_slot(&mut m, entry, 111);
            let tag_b3_then = load_slot(&mut m, entry, 112);
            let tag_b3_else = load_slot(&mut m, entry, 113);
            let base_fb = load_slot(&mut m, entry, 114);
            let mut fb_seq = 0u32;
            let mut next_fb = |m: &mut Module| -> V {
                fb_seq += 1;
                let c = m.i32(fb_seq);
                m.bin(entry, Bin::Add, base_fb, c)
            };

            let b1_then = m.new_block();
            let b1_else = m.new_block();
            let join1 = m.new_block();
            let b2_then = m.new_block();
            let b2_else = m.new_block();
            let join2 = m.new_block();
            let b3_then = m.new_block();
            let b3_else = m.new_block();
            let exit = m.new_block();
            m.terminate(entry, Term::CondBr(br0, b1_then, b1_else));

            // Diamond 1 (`b1_then` / `b1_else` -> `join1`):
            // `t[0..=6]` and `f[0..=6]` fit within `MAX_SET = 8` on every path through
            // `phi3 -> phi2 -> phi1` and unwrap. `t[7..=10]` and `f[7..=10]` overflow
            // `MAX_SET = 8` (directly in `b3` or via DFS Visit-1 saturation before `phi2`
            // shrinks from 8 to 7) and stay conservatively guarded.
            let kept_t0_then = m.select(b1_then, t[0], arms[0].0, arms[0].1);
            let kept_t4_then = m.select(b1_then, t[4], arms[20].0, arms[20].1);
            let kept_f0_then = m.select(b1_then, f[0], arms[2].1, arms[2].0);
            let kept_f4_then = m.select(b1_then, f[4], arms[21].1, arms[21].0);
            let over_t7_then = m.select(b1_then, t[7], arms[4].0, arms[4].1);
            let over_t9_then = m.select(b1_then, t[9], arms[1].0, arms[1].1);
            let over_t10_then = m.select(b1_then, t[10], arms[5].0, arms[5].1);
            let over_f7_then = m.select(b1_then, f[7], arms[6].1, arms[6].0);
            let over_f9_then = m.select(b1_then, f[9], arms[3].1, arms[3].0);
            let over_f10_then = m.select(b1_then, f[10], arms[7].1, arms[7].0);
            let req_path_t = m.select(b1_then, t_only_then, arms[8].0, arms[8].1);
            let req_path_f = m.select(b1_then, f_only_then, arms[9].1, arms[9].0);
            let v1_then = [
                kept_t0_then,
                kept_t4_then,
                kept_f0_then,
                kept_f4_then,
                over_t7_then,
                over_t9_then,
                over_t10_then,
                over_f7_then,
                over_f9_then,
                over_f10_then,
                req_path_t,
                req_path_f,
            ]
            .into_iter()
            .reduce(|acc, x| m.bin(b1_then, Bin::Add, acc, x))
            .unwrap();

            // `phi_shared` merges a saturated 8-guard consumer (`b3_then`) with a narrow
            // 3-guard consumer (`exit`), so `t[5]` / `f[5]` must stay guarded.
            let sh_kept_t0 = m.select(b1_then, t[0], arms[16].0, arms[16].1);
            let sh_kept_f0 = m.select(b1_then, f[0], arms[17].1, arms[17].0);
            let sh_req_t5 = m.select(b1_then, t[5], arms[18].0, arms[18].1);
            let sh_req_f5 = m.select(b1_then, f[5], arms[19].1, arms[19].0);
            let sh_then = [sh_kept_t0, sh_kept_f0, sh_req_t5, sh_req_f5]
                .into_iter()
                .reduce(|acc, x| m.bin(b1_then, Bin::Add, acc, x))
                .unwrap();
            m.terminate(b1_then, Term::Br(join1));

            // Direct select chain on `b1_else` incoming edge exercises PHI-operand rewriting.
            let req_unheld_t = m.select(b1_else, t_req, arms[10].0, arms[10].1);
            let req_unheld_f = m.select(b1_else, f_req, arms[11].1, arms[11].0);
            let core_else = m.bin(b1_else, Bin::Add, req_unheld_t, req_unheld_f);
            let over_f8_else = m.select(b1_else, f[8], arms[12].1, core_else);
            let over_t8_else = m.select(b1_else, t[8], over_f8_else, arms[13].1);
            let kept_f6_else = m.select(b1_else, f[6], arms[14].1, over_t8_else);
            let kept_t6_else = m.select(b1_else, t[6], kept_f6_else, arms[15].1);
            let sh_else = m.bin(b1_else, Bin::Xor, arms[0].0, arms[19].0);
            m.terminate(b1_else, Term::Br(join1));

            let phi1 = m.phi(join1, i32t);
            m.set_phi(phi1, vec![(v1_then, b1_then), (kept_t6_else, b1_else)]);
            let phi_shared = m.phi(join1, i32t);
            m.set_phi(phi_shared, vec![(sh_then, b1_then), (sh_else, b1_else)]);
            m.terminate(join1, Term::CondBr(br1, b2_then, b2_else));

            let mut wrap_guards =
                |m: &mut Module, blk: usize, inner: V, t_gs: &[V], f_gs: &[V]| -> V {
                    let mut cur = inner;
                    for &fg in f_gs.iter().rev() {
                        let fb = next_fb(m);
                        cur = m.select(blk, fg, fb, cur);
                    }
                    for &tg in t_gs.iter().rev() {
                        let fb = next_fb(m);
                        cur = m.select(blk, tg, cur, fb);
                    }
                    cur
                };

            // Diamond 2 (`b2_then` / `b2_else` -> `join2`): refills slot 8 with `t[9]` / `f[9]`
            // and overflows again on `t[10]` / `f[10]`.
            let s2_then_in = m.bin(b2_then, Bin::Add, phi1, tag_b2_then);
            let s2_then = wrap_guards(&mut m, b2_then, s2_then_in, &[t[9], t[10]], &[f[9], f[10]]);
            m.terminate(b2_then, Term::Br(join2));

            let s2_else_in = m.bin(b2_else, Bin::Xor, phi1, tag_b2_else);
            let s2_else = wrap_guards(&mut m, b2_else, s2_else_in, &[t[9], t[10]], &[f[9], f[10]]);
            m.terminate(b2_else, Term::Br(join2));

            let phi2 = m.phi(join2, i32t);
            m.set_phi(phi2, vec![(s2_then, b2_then), (s2_else, b2_else)]);
            m.terminate(join2, Term::CondBr(br2, b3_then, b3_else));

            // Diamond 3 (`b3_then` / `b3_else` -> `exit`): each arm saturates `MAX_SET = 8`
            // with 4 exit guards + 4 arm guards, dropping `t[7..=8]` and `f[7..=8]`, before
            // `phi2` intersects away `t_only_*` / `f_only_*` down to 7 shared guards.
            let b3_then_sum = m.bin(b3_then, Bin::Add, phi2, phi_shared);
            let b3_then_in = m.bin(b3_then, Bin::Add, b3_then_sum, tag_b3_then);
            let s3_then = wrap_guards(
                &mut m,
                b3_then,
                b3_then_in,
                &[t[4], t[5], t[6], t_only_then, t[7], t[8]],
                &[f[4], f[5], f[6], f_only_then, f[7], f[8]],
            );
            m.terminate(b3_then, Term::Br(exit));

            let b3_else_in = m.bin(b3_else, Bin::Xor, phi2, tag_b3_else);
            let s3_else = wrap_guards(
                &mut m,
                b3_else,
                b3_else_in,
                &[t[4], t[5], t[6], t_only_else, t[7], t[8]],
                &[f[4], f[5], f[6], f_only_else, f[7], f[8]],
            );
            m.terminate(b3_else, Term::Br(exit));

            let phi3 = m.phi(exit, i32t);
            m.set_phi(phi3, vec![(s3_then, b3_then), (s3_else, b3_else)]);
            let out_main = wrap_guards(&mut m, exit, phi3, &t[0..4], &f[0..4]);
            m.call(exit, writes, vec![out_main, z]);

            let narrow_hop = m.bin(exit, Bin::Add, phi_shared, tag_b2_then);
            let out_narrow = wrap_guards(&mut m, exit, narrow_hop, &t[0..3], &f[0..3]);
            m.call(exit, writes, vec![out_narrow, k1]);
            m.terminate(exit, Term::Ret);

            let probes = Probes {
                phi1,
                unwrapped: [
                    kept_t0_then,
                    kept_t4_then,
                    kept_f0_then,
                    kept_f4_then,
                    kept_t6_else,
                    kept_f6_else,
                    sh_kept_t0,
                    sh_kept_f0,
                ],
                overflow_kept: [
                    over_t7_then,
                    over_t9_then,
                    over_t10_then,
                    over_f7_then,
                    over_f9_then,
                    over_f10_then,
                    over_t8_else,
                    over_f8_else,
                ],
                required_kept: [
                    req_path_t,
                    req_path_f,
                    req_unheld_t,
                    req_unheld_f,
                    sh_req_t5,
                    sh_req_f5,
                ],
                over_t8_else,
            };
            (m, probes)
        };

        let (m_ref, _) = build();
        m_ref.write();

        for passes in [FOLD | REUSE | DEAD, ALL] {
            let (mut m_opt, probes) = build();
            m_opt.optimise(passes);
            m_opt.write();

            assert_eq!(
                m_opt.reached().iter().filter(|&&r| r).count(),
                10,
                "passes={passes}: all 10 multi-diamond blocks must remain reachable"
            );
            let live_selects: Vec<V> = m_opt
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .filter(|&&i| matches!(m_opt.insts[i as usize].op, Op::Select(..)))
                .map(|&i| V::Inst(i))
                .collect();

            for v in probes.unwrapped {
                assert!(
                    !live_selects.contains(&v),
                    "passes={passes}: within-cap select {v:?} must unwrap across PHIs"
                );
            }
            for v in probes.overflow_kept {
                assert!(
                    live_selects.contains(&v),
                    "passes={passes}: overflow select {v:?} past MAX_SET=8 must stay guarded"
                );
            }
            for v in probes.required_kept {
                assert!(
                    live_selects.contains(&v),
                    "passes={passes}: semantically required select {v:?} must never be removed"
                );
            }
            let V::Inst(phi1_id) = probes.phi1 else {
                panic!("phi1 must be inst");
            };
            let Op::Phi(ref phi1_inc) = m_opt.insts[phi1_id as usize].op else {
                panic!("phi1 must remain a phi");
            };
            assert!(
                phi1_inc.iter().any(|&(v, _)| v == probes.over_t8_else),
                "passes={passes}: phi1 else-edge must unwrap within-cap guards and stop at overflow select"
            );

            let base_env = |br_mask: u32| -> FxHashMap<u32, u32> {
                let mut env = FxHashMap::default();
                for bit in 0..3u32 {
                    env.insert(1 + bit, (br_mask >> bit) & 1);
                }
                for i in 0..11u32 {
                    env.insert(10 + i, 1);
                    env.insert(30 + i, 0);
                }
                env.insert(50, 1);
                env.insert(51, 1);
                env.insert(52, 0);
                env.insert(53, 0);
                env.insert(54, 1);
                env.insert(55, 0);
                for slot in 60..=114u32 {
                    env.insert(slot, slot.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A);
                }
                env
            };

            // Verify every required select is observable and preserved across flips.
            for (br_mask, slot, flipped, out_idx) in [
                (0b011u32, 50u32, 0u32, 0usize),
                (0b011, 52, 1, 0),
                (0b010, 54, 0, 0),
                (0b010, 55, 1, 0),
                (0b111, 15, 0, 1),
                (0b111, 35, 1, 1),
            ] {
                let env_base = base_env(br_mask);
                let mut env_flip = env_base.clone();
                env_flip.insert(slot, flipped);
                let ref_base = eval_module(&m_ref, &env_base);
                let ref_flip = eval_module(&m_ref, &env_flip);
                assert_ne!(
                    ref_base[out_idx], ref_flip[out_idx],
                    "slot {slot} must be semantically observable in output {out_idx}"
                );
                assert_eq!(eval_module(&m_opt, &env_base), ref_base);
                assert_eq!(eval_module(&m_opt, &env_flip), ref_flip);
            }

            // All 8 CFG branch paths and single-predicate perturbations across all 28 predicates.
            let all_pred_slots: Vec<u32> = (10..21).chain(30..41).chain(50..=55).collect();
            for br_mask in 0..8u32 {
                let env = base_env(br_mask);
                assert_eq!(eval_module(&m_opt, &env), eval_module(&m_ref, &env));
                for &slot in &all_pred_slots {
                    let mut tweaked = env.clone();
                    tweaked.insert(slot, tweaked[&slot] ^ 1);
                    assert_eq!(
                        eval_module(&m_opt, &tweaked),
                        eval_module(&m_ref, &tweaked),
                        "passes={passes}, br_mask={br_mask:#b}, flipped slot={slot}"
                    );
                }
            }

            // Pseudo-random truth assignments mixing true/false guards and branch paths.
            let mut rng = 0xD1B5_4A32_D192_ED03u64;
            for seed in 0..256u32 {
                let mut env = FxHashMap::default();
                for slot in (1..=3).chain(10..21).chain(30..41).chain(50..=55) {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    env.insert(slot, (rng & 1) as u32);
                }
                for slot in 60..=114u32 {
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    env.insert(slot, (rng >> 32) as u32 ^ seed);
                }
                assert_eq!(
                    eval_module(&m_opt, &env),
                    eval_module(&m_ref, &env),
                    "passes={passes}: mismatch on random assignment {seed}"
                );
            }
        }
    }

    #[test]
    fn simplify_cfg_coalesces_chains_dead_diamonds_and_unlocks_cross_block_loads() {
        // 1. Chain `entry -> b1 -> b2` with chained single-pred phis and duplicate
        //    shared loads after an LDS store: coalescing into `entry` unlocks
        //    within-block `LOADS` reuse across the former block boundary.
        let mut k = kit();
        let i32t = k.m.int(32);
        let arr = k.m.array(4, i32t);
        let lds = k.m.global("lds", arr, 3);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let (b1, b2) = (k.m.new_block(), k.m.new_block());

        let ptr0 = k.m.element(k.b, lds, k0);
        let ld0 = k.m.load(k.b, ptr0);
        k.m.store(k.b, ptr0, ld0);
        k.m.terminate(k.b, Term::Br(b1));

        let p1 = k.m.phi(b1, i32t);
        k.m.set_phi(p1, vec![(ld0, k.b)]);
        let ld1 = k.m.load(b1, ptr0);
        k.m.terminate(b1, Term::Br(b2));

        let p2 = k.m.phi(b2, i32t);
        k.m.set_phi(p2, vec![(p1, b1)]);
        let ld2 = k.m.load(b2, ptr0);
        let sum = k.m.bin(b2, Bin::Add, p2, ld1);
        let sum2 = k.m.bin(b2, Bin::Add, sum, ld2);
        k.m.call(b2, k.writes, vec![sum2, k1]);
        k.m.terminate(b2, Term::Ret);

        k.m.optimise(FOLD | REUSE | LOADS | DEAD);
        let reached = k.m.reached();
        assert_eq!(reached.iter().filter(|&&r| r).count(), 1);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        let load_count = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&id| matches!(k.m.insts[id as usize].op, Op::Load(_)))
            .count();
        assert_eq!(load_count, 2, "cross-block duplicate LDS load after store must reuse");
        k.m.write();

        // 2. Empty dead diamond collapses completely into a single straight-line block.
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let c = m.cmp(b, pred::IULT, x, y);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(c, then, other));
        let _dead_then = m.bin(then, Bin::Add, x, y);
        let _dead_other = m.bin(other, Bin::Xor, x, y);
        m.terminate(then, Term::Br(join));
        m.terminate(other, Term::Br(join));
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, then), (x, other)]);
        m.call(join, writes, vec![p, y]);
        m.terminate(join, Term::Ret);
        m.optimise(ALL);
        assert_eq!(m.reached().iter().filter(|&&r| r).count(), 1);
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
        assert_eq!(stores(&m, b), [[x, y]]);
        m.write();

        // 3. Negative controls: live loop header and degenerate dead phi cycle.
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let (head, pre, dead_cyc, exit) =
            (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::Br(head));
        let iv = k.m.phi(head, i32t);
        let next = k.m.bin(head, Bin::Add, iv, k1);
        let more = k.m.cmp(head, pred::IULT, next, k4);
        k.m.terminate(head, Term::CondBr(more, head, pre));
        k.m.set_phi(iv, vec![(k0, k.b), (next, head)]);
        k.m.call(pre, k.writes, vec![next, k0]);
        k.m.terminate(pre, Term::Br(dead_cyc));
        let ca = k.m.phi(dead_cyc, i32t);
        let cb = k.m.phi(dead_cyc, i32t);
        k.m.set_phi(ca, vec![(cb, pre)]);
        k.m.set_phi(cb, vec![(ca, pre)]);
        k.m.call(dead_cyc, k.writes, vec![next, k1]);
        k.m.terminate(dead_cyc, Term::Br(exit));
        k.m.terminate(exit, Term::Ret);
        // Without DEAD first, dead phi cycle prevents merging `dead_cyc` into `pre`.
        k.m.optimise(FOLD);
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Br(t)) if t == dead_cyc));
        assert!(!k.m.blocks[dead_cyc].phis.is_empty());
        k.m.write();
        // With FULL passes, `drop_dead_insts` clears the dead cycle and coalesces cleanly.
        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, pre), [[next, k0], [next, k1]]);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_eliminates_loop_bitcasts_preserves_bits_and_validates() {
        // 1. Unit IR: i32 PHI carrying Bitcast(f32 -> i32), -0.0, and qNaN retypes to f32.
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_nzero, k_nan) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x8000_0000),
            k.m.i32(0x7fc0_0001),
        );
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let pick_nan = k.m.cmp(k.b, pred::EQ, init_bits, k0);
        let br_nan = k.m.new_block();
        let br_nzero = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(pick_nan, br_nan, br_nzero));
        k.m.terminate(br_nan, Term::Br(head));
        k.m.terminate(br_nzero, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let f_phi = k.m.phi(head, i32t);
        let f_val = k.m.cast(head, Cast::Bitcast, f_phi, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let f_next = k.m.bin(head, Bin::Add, f_val, one_f);
        let f_next_i = k.m.cast(head, Cast::Bitcast, f_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(idx, vec![(k0, br_nan), (k0, br_nzero), (next_idx, head)]);
        k.m.set_phi(
            f_phi,
            vec![(k_nan, br_nan), (k_nzero, br_nzero), (f_next_i, head)],
        );

        let f_exit = k.m.cast(exit, Cast::Bitcast, f_phi, f32t);
        let f_exit_scaled = k.m.bin(exit, Bin::Add, f_exit, one_f);
        let f_exit_int = k.m.cast(exit, Cast::FpToSi, f_exit_scaled, i32t);
        let out_mix = k.m.bin(exit, Bin::Add, f_exit_int, idx);
        k.m.call(exit, k.writes, vec![k0, out_mix]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let V::Inst(idx_id) = idx else { unreachable!() };
        let V::Inst(f_phi_id) = f_phi else { unreachable!() };
        assert_eq!(k.m.insts[idx_id as usize].ty, i32t, "integer induction phi stays i32");
        assert_eq!(k.m.insts[f_phi_id as usize].ty, f32t, "float loop phi must retype to f32");
        let Op::Phi(inc) = &k.m.insts[f_phi_id as usize].op else {
            panic!()
        };
        let has_bits = |bits: u32| {
            inc.iter().any(|&(v, _)| match v {
                V::Const(c) => matches!(k.m.consts[c as usize].1, Const::Float(b) if b == bits),
                _ => false,
            })
        };
        assert!(has_bits(0x7fc0_0001), "NaN payload bit pattern must be preserved");
        assert!(has_bits(0x8000_0000), "-0.0 bit pattern must be preserved");
        assert!(inc.iter().any(|&(v, _)| v == f_next), "backedge must take f_next directly");

        // 2. Real Shader container validated by dxil.dll.
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, si32, sf32) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![sf32; 4]);
        let (sk0, sk1, sk4) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let seed_cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, sk0]);
        let seed_f = s.m.extract(e, seed_cb, 0);
        let seed_f_i = s.m.cast(e, Cast::Bitcast, seed_f, si32);
        let head_b = s.m.new_block();
        let exit_b = s.m.new_block();
        s.m.terminate(e, Term::Br(head_b));
        let i_phi = s.m.phi(head_b, si32);
        let acc_i_phi = s.m.phi(head_b, si32);
        let acc_f = s.m.cast(head_b, Cast::Bitcast, acc_i_phi, sf32);
        let half_f = s.m.f32(0.5f32.to_bits());
        let acc_next_f = s.m.bin(head_b, Bin::Add, acc_f, half_f);
        let acc_next_i = s.m.cast(head_b, Cast::Bitcast, acc_next_f, si32);
        let i_next = s.m.bin(head_b, Bin::Add, i_phi, sk1);
        let cont = s.m.cmp(head_b, pred::IULT, i_next, sk4);
        s.m.terminate(head_b, Term::CondBr(cont, head_b, exit_b));
        s.m.set_phi(i_phi, vec![(sk0, e), (i_next, head_b)]);
        s.m.set_phi(acc_i_phi, vec![(seed_f_i, e), (acc_next_i, head_b)]);
        let final_f = s.m.cast(exit_b, Cast::Bitcast, acc_i_phi, sf32);
        let uav = s.heap_handle(exit_b, sk0, false, false, (11 | 0x1000, 0));
        let undef_f = s.m.undef(sf32);
        let undef = s.m.undef(si32);
        let mask1 = s.m.i8(1);
        s.op(
            exit_b,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, sk0, undef, final_f, undef_f, undef_f, undef_f, mask1, sk4],
        );
        s.m.terminate(exit_b, Term::Ret);

        let V::Inst(acc_phi_id) = acc_i_phi else { unreachable!() };
        s.m.optimise(ALL);
        assert_eq!(s.m.insts[acc_phi_id as usize].ty, sf32);
        let mut dxil = s.finish();
        #[cfg(windows)]
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut dxil).unwrap();
        }
    }

    #[test]
    fn retype_float_phis_rejects_signaling_nan_bits() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_snan, k_inf) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x7f80_0001),
            k.m.i32(0x7f80_0000),
        );
        let sel_in = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::EQ, sel_in, k0);
        let (br_a, br_b, head, exit) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(k.b, Term::CondBr(cond, br_a, br_b));
        k.m.terminate(br_a, Term::Br(head));
        k.m.terminate(br_b, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let snan_phi = k.m.phi(head, i32t);
        let inf_phi = k.m.phi(head, i32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let snan_f = k.m.cast(head, Cast::Bitcast, snan_phi, f32t);
        let snan_next = k.m.bin(head, Bin::Add, snan_f, one_f);
        let snan_next_i = k.m.cast(head, Cast::Bitcast, snan_next, i32t);
        let inf_f = k.m.cast(head, Cast::Bitcast, inf_phi, f32t);
        let inf_next = k.m.bin(head, Bin::Add, inf_f, one_f);
        let inf_next_i = k.m.cast(head, Cast::Bitcast, inf_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(idx, vec![(k0, br_a), (k0, br_b), (next_idx, head)]);
        k.m.set_phi(
            snan_phi,
            vec![(k_snan, br_a), (k_inf, br_b), (snan_next_i, head)],
        );
        k.m.set_phi(
            inf_phi,
            vec![(k_inf, br_a), (k_inf, br_b), (inf_next_i, head)],
        );

        let snan_out = k.m.cast(exit, Cast::Bitcast, snan_phi, f32t);
        let inf_out = k.m.cast(exit, Cast::Bitcast, inf_phi, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, snan_out, inf_out);
        let sum_i = k.m.cast(exit, Cast::FpToUi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let V::Inst(snan_id) = snan_phi else { unreachable!() };
        let V::Inst(inf_id) = inf_phi else { unreachable!() };
        assert_eq!(k.m.insts[snan_id as usize].ty, i32t, "sNaN incoming phi must remain i32");
        assert_eq!(k.m.insts[inf_id as usize].ty, f32t, "Inf incoming phi may retype to f32");
        k.m.write();
    }

    #[test]
    fn retype_float_phis_prunes_candidates_feeding_unretyped_cyclic_i32_phi() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
        let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);

        let loop1 = k.m.new_block();
        let loop2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(loop1));

        let idx = k.m.phi(loop1, i32t);
        let p = k.m.phi(loop1, i32t);
        let s = k.m.phi(loop1, i32t);
        let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
        let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
        let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
        let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
        k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
        k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
        k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
        k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);

        // Cyclic `i32` consumer PHI `q` never reaches a bitcast user, so it stays `i32`.
        // `p` feeds `q`, and `s` consumes `p`; both must be pruned so no dangling `f32`
        // edge enters `q` and no unresolved `s` input remains.
        let q = k.m.phi(loop2, i32t);
        let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
        k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
        k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));

        let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
        let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
        let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(!k.m.retype_float_phis());
        for phi_v in [p, s, q] {
            let V::Inst(id) = phi_v else { unreachable!() };
            let phi_ty = k.m.insts[id as usize].ty;
            assert_eq!(phi_ty, i32t, "PHI {id} must stay i32");
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            for &(v, _) in inc {
                assert_eq!(
                    k.m.type_of(v),
                    phi_ty,
                    "PHI {id} incoming {v:?} must match PHI type"
                );
            }
        }
        k.m.write();
    }

    #[test]
    fn phase3_lca_licm_chunked_coalesce_and_bounds_safety() {
        use crate::emit::shader::{SLOT_TABLES, Shader};
        let mut s = Shader::new(false);
        s.threads = Some([32, 1, 1]);
        let i32t = s.t.i32;
        let f32t = s.t.f32;
        let undef = s.m.undef(i32t);
        let entry = s.entry;
        let t252 = s.root_srv_handle(SLOT_TABLES);
        let root_srv = s.root_srv_handle(0);
        let udata = s.user_data_handle();
        s.user_data = 4;
        let c0 = s.m.i32(0);
        let c1 = s.m.i32(1);
        let c4 = s.m.i32(4);
        let c16 = s.m.i32(16);
        let c20 = s.m.i32(20);
        let c24 = s.m.i32(24);
        let c28 = s.m.i32(28);
        let m1 = s.m.i8(1);
        let m15 = s.m.i8(15);

        let cb = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[udata, c0]);
        let r0 = s.m.extract(entry, cb, 0);
        let r1 = s.m.extract(entry, cb, 1);
        let r2 = s.m.extract(entry, cb, 2);
        // Table base ((r0 >> 5) << 2): max_u32 = 0x1fff_fffc < 0x7fff_ffc0
        let k5 = s.m.i32(5);
        let k2 = s.m.i32(2);
        let shr_t = s.m.bin(entry, Bin::LShr, r0, k5);
        let base_t = s.m.bin(entry, Bin::Shl, shr_t, k2);
        let cond = s.m.cmp(entry, pred::NE, r1, c0);
        let br_l = s.m.new_block();
        let br_r = s.m.new_block();
        let join = s.m.new_block();
        s.m.terminate(entry, Term::CondBr(cond, br_l, br_r));

        // Sibling branches both read t252[base_t + 16] and decode a heap SRV handle
        let mut branch_vals = Vec::new();
        for blk in [br_l, br_r] {
            let off = s.m.bin(blk, Bin::Add, base_t, c16);
            let tbl = s.op(blk, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[t252, off, undef, m1, c4]);
            let slot_f = s.m.extract(blk, tbl, 0);
            let slot = s.m.cast(blk, Cast::Bitcast, slot_f, i32t);
            let h = s.heap_handle(blk, slot, false, false, (11, 0));
            // Aligned base `r2 * 16` + chunked offsets +16, +20, +24, +28 -> must coalesce to 1x mask=15, align=16!
            let abase = s.m.bin(blk, Bin::Mul, r2, c16);
            let mut sum = s.m.f32(0);
            for k in [c16, c20, c24, c28] {
                let boff = s.m.bin(blk, Bin::Add, abase, k);
                let ld = s.op(blk, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, boff, undef, m1, c4]);
                let fv = s.m.extract(blk, ld, 0);
                sum = s.m.bin(blk, Bin::Add, sum, fv);
            }
            // Root SRV with dynamic offset MUST keep UMin(0x7fff_ffc0)!
            let rld = s.op(blk, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[root_srv, r2, undef, m1, c4]);
            let rf = s.m.extract(blk, rld, 0);
            let total = s.m.bin(blk, Bin::Add, sum, rf);
            branch_vals.push((total, blk));
            s.m.terminate(blk, Term::Br(join));
        }

        // Unaligned Heap UAV Store4 MUST keep UMin(0x7fff_ffc0)!
        let uav_h = s.heap_handle(join, c1, false, false, (11 | 0x1000, 0));
        let merged = s.m.phi(join, f32t);
        s.m.set_phi(merged, branch_vals);
        s.op(
            join,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav_h, r2, undef, merged, merged, merged, merged, m15, c4],
        );
        s.m.terminate(join, Term::Ret);

        s.m.optimise(ALL);

        // 1. t252 load hoisted to LCA (`entry`): only 1 t252 rawBufferLoad remains!
        let mut t252_loads = 0usize;
        let mut coalesced_a16 = 0usize;
        let mut umin_7fff_count = 0usize;
        for blk in &s.m.blocks {
            for &id in &blk.body {
                if let Op::Call(f, args) = &s.m.insts[id as usize].op {
                    let name = s.m.funcs[*f as usize].name.as_str();
                    if name == "dx.op.rawBufferLoad.f32" {
                        if args[1] == t252 {
                            t252_loads += 1;
                        }
                        if s.m.int_k(args[4]).is_some_and(|(_, m)| m == 15)
                            && s.m.int_k(args[5]).is_some_and(|(_, a)| a == 16)
                        {
                            coalesced_a16 += 1;
                        }
                    } else if name == "dx.op.binary.i32"
                        && s.m.int_k(args[0]).is_some_and(|(_, op)| op == 40)
                        && s.m.int_k(args[2]).is_some_and(|(_, lim)| lim == 0x7fff_ffc0)
                    {
                        umin_7fff_count += 1;
                    }
                }
            }
        }
        assert_eq!(t252_loads, 1, "sibling t252 loads must hoist to LCA");
        assert!(coalesced_a16 >= 1, "chunked +16..+28 loads must coalesce to mask=15, align=16");
        // Root SRV + unaligned Heap UAV Store4 must keep their UMin clamps (not stripped to 0)!
        assert!(
            umin_7fff_count >= 2,
            "Root SRV and unaligned Heap UAV Store4 must preserve UMin(0x7fff_ffc0), got {umin_7fff_count}"
        );

        let mut dxil = s.finish();
        #[cfg(windows)]
        if let Ok(mut v) = crate::emit::validator::Validator::load(
            crate::emit::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut dxil).unwrap();
        }
    }

    fn three_handle_indices(flags: [bool; 3]) -> [V; 3] {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let bool_t = m.int(1);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, bool_t, bool_t]);
        m.ptr(heap_ty);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t, i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let (k95, k0, k1, k218) = (m.i32(95), m.i32(0), m.i32(1), m.i32(218));
        let no = m.bool(false);
        let lane = m.call(b, tid, vec![k95, k0]);
        let mut handles = Vec::new();
        for flag in flags {
            let index = m.bin(b, Bin::Add, lane, k1);
            let flag = m.bool(flag);
            handles.push(m.call(b, heap, vec![k218, index, no, flag]));
        }
        m.call(b, sink, vec![k0, handles[0], handles[1], handles[2]]);
        m.terminate(b, Term::Ret);
        m.optimise(REUSE);
        let index = |m: &Module, h: V| {
            let V::Inst(i) = h else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        };
        [index(&m, handles[0]), index(&m, handles[1]), index(&m, handles[2])]
    }

    #[test]
    fn indices_of_one_kind_still_merge_after_one_of_the_other_kind() {
        // Uniform, then two non-uniform: the two non-uniform indices merge,
        // kept apart from the uniform one (amdxc64 +0x861b9f crash fix).
        let [u, n1, n2] = three_handle_indices([false, true, true]);
        assert_ne!(u, n1);
        assert_eq!(n1, n2);
        // The other way round.
        let [n, u1, u2] = three_handle_indices([true, false, false]);
        assert_ne!(n, u1);
        assert_eq!(u1, u2);
        // All of one kind: one value.
        let [a, b, c] = three_handle_indices([true, true, true]);
        assert!(a == b && b == c);
    }

    #[test]
    fn branch_on_plain_conditions_eliminates_negated_condbr() {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let entry = m.new_block();
        let then_b = m.new_block();
        let else_b = m.new_block();
        let (k95, k0, k1, k2) = (m.i32(95), m.i32(0), m.i32(1), m.i32(2));
        let lane = m.call(entry, tid, vec![k95, k0]);
        let cmp = m.cmp(entry, pred::NE, lane, k0);
        let yes = m.bool(true);
        let neg = m.bin(entry, Bin::Xor, cmp, yes);
        m.terminate(entry, Term::CondBr(neg, then_b, else_b));
        m.call(then_b, sink, vec![k1]);
        m.terminate(then_b, Term::Ret);
        m.call(else_b, sink, vec![k2]);
        m.terminate(else_b, Term::Ret);

        m.optimise(FOLD | DEAD);
        assert!(
            matches!(m.blocks[entry].term, Some(Term::CondBr(c, t, f)) if c == cmp && t == else_b && f == then_b),
            "expected inverted branch to target (else, then) on raw cmp, got {:?}",
            m.blocks[entry].term,
        );
    }

    #[test]
    fn fold_preserves_heap_index_kinds_across_single_value_phis() {
        let mut m = Module::default();
        let (i32t, void, i1t) = (m.int(32), m.void(), m.int(1));
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        m.ptr(heap_ty);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t, i32t]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);

        let b0 = m.new_block();
        let b1 = m.new_block();
        let b2 = m.new_block();
        let join = m.new_block();
        let (k95, k0, k1, k218) = (m.i32(95), m.i32(0), m.i32(1), m.i32(218));
        let x = m.call(b0, tid, vec![k95, k0]);
        let cond = m.cmp(b0, pred::IULT, x, k1);
        m.terminate(b0, Term::CondBr(cond, b1, b2));
        m.terminate(b1, Term::Br(join));
        m.terminate(b2, Term::Br(join));

        let p_u = m.phi(join, i32t);
        m.set_phi(p_u, vec![(x, b1), (x, b2)]);
        let p_nu = m.phi(join, i32t);
        m.set_phi(p_nu, vec![(x, b1), (x, b2)]);

        let no = m.bool(false);
        let yes = m.bool(true);
        let hu = m.call(join, heap, vec![k218, p_u, no, no]);
        let hnu = m.call(join, heap, vec![k218, p_nu, no, yes]);
        m.call(join, sink, vec![hu, hnu]);
        m.terminate(join, Term::Ret);

        m.optimise(FOLD);
        let idx = |h: V| {
            let V::Inst(i) = h else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        };
        assert_ne!(
            idx(hu),
            idx(hnu),
            "FOLD must not merge a uniform and non-uniform heap index into one value (#6121)"
        );
    }
}
