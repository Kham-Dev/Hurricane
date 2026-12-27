//! Ensures every thread in a compute workgroup meets at group barriers (`dx.op.barrier` with
//! `SyncThreadGroup`) when a divergent early-return branch skips over the barrier body.
//!
//! Console shaders sometimes gate the whole compute body behind an early-return bounds check
//! (`if (idle) return; ... barrier(); ...`), relying on console wave/group semantics or uniform
//! dispatches. On AMD RDNA Wave64, if some lanes of a workgroup take the early return while
//! sibling lanes reach `s_barrier`, the GPU hangs (`DXGI_ERROR_DEVICE_HUNG`).
//!
//! This pass walks idle threads through every group barrier before returning, carrying SSA values
//! across the split meeting blocks via `phi(undef, running)` or rematerialized pure/GEP ops,
//! and rolls back atomically if any invariant is not satisfied.

use std::collections::{HashMap, HashSet};

use super::super::{Cast, Inst, Module, Op, Term, TypeDef, V, for_each_operand, successors};
use super::{Effect, Tree, map_operands};

const WAITS_FOR_GROUP: u32 = 1;

struct Skip {
    from: usize,
    idle: V,
    idle_when: bool,
    end: usize,
}

struct Meeting {
    at: usize,
    idle_from: usize,
    running_from: usize,
    rest: usize,
}

struct Carried {
    meetings: Vec<Meeting>,
    tree: Tree,
    home: Vec<usize>,
    effects: Vec<Effect>,
    known: HashMap<(u32, usize), V>,
    made: Vec<Vec<u32>>,
}

/// Immediate post-dominators for reached blocks in `tree`, indexed by block ID plus a virtual
/// exit node at index `m.blocks.len()`. Unreachable-from-exit blocks hold `usize::MAX`.
pub(super) fn post_dominators(m: &Module, tree: &Tree) -> Vec<usize> {
    let n = m.blocks.len();
    let exit = n;
    let mut reached = vec![false; n];
    for &b in &tree.order {
        reached[b] = true;
    }
    let mut rev_succs = vec![Vec::new(); n + 1];
    let mut fwd_succs = vec![Vec::new(); n + 1];
    for &b in &tree.order {
        let succs = successors(m.blocks[b].term);
        if succs.is_empty() {
            rev_succs[exit].push(b);
            fwd_succs[b].push(exit);
        } else {
            for &s in succs.iter() {
                if reached[s] {
                    rev_succs[s].push(b);
                    fwd_succs[b].push(s);
                }
            }
        }
    }
    // Reverse postorder on the reversed graph starting at virtual `exit`.
    let mut seen = vec![false; n + 1];
    let mut post = Vec::new();
    let mut stack = vec![(exit, 0usize)];
    seen[exit] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match rev_succs[b].get(k) {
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
    let mut rpo_num = vec![usize::MAX; n + 1];
    for (idx, &b) in post.iter().enumerate() {
        rpo_num[b] = idx;
    }
    let mut ipdom = vec![usize::MAX; n + 1];
    ipdom[exit] = exit;
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &post[1..] {
            let mut new = usize::MAX;
            for &s in &fwd_succs[b] {
                if ipdom[s] == usize::MAX {
                    continue;
                }
                if new == usize::MAX {
                    new = s;
                    continue;
                }
                let (mut x, mut y) = (s, new);
                while x != y {
                    while rpo_num[x] > rpo_num[y] {
                        x = ipdom[x];
                    }
                    while rpo_num[y] > rpo_num[x] {
                        y = ipdom[y];
                    }
                }
                new = x;
            }
            if ipdom[b] != new {
                ipdom[b] = new;
                changed = true;
            }
        }
    }
    ipdom
}

fn always_reaches(post: &[usize], from: usize, to: usize) -> bool {
    let end = post.len() - 1;
    let mut at = from;
    while at != to {
        if at == end || post[at] == usize::MAX {
            return false;
        }
        at = post[at];
    }
    true
}

impl Module {
    /// Rewrites divergent early-return skips over group barriers so all workgroup threads meet
    /// at every `dx.op.barrier` carrying `SyncThreadGroup`.
    pub(super) fn meet_at_group_barriers(&mut self) -> bool {
        !self.group_barriers_meet() && self.checked_rewrite(Self::walk_idle_threads_to_barriers)
    }

    pub(super) fn group_barriers_meet(&self) -> bool {
        if self.blocks.is_empty() {
            return true;
        }
        let tree = self.dominator_tree();
        let mut work: Vec<usize> = self.group_barriers(&tree).into_iter().map(|(b, _)| b).collect();
        if work.is_empty() {
            return true;
        }
        let post = post_dominators(self, &tree);
        let mut memo = HashMap::new();
        let mut seen: HashSet<usize> = work.iter().copied().collect();
        while let Some(site) = work.pop() {
            for &b in &tree.order {
                let Some(Term::CondBr(c, yes, no)) = self.blocks[b].term else { continue };
                if always_reaches(&post, yes, site) == always_reaches(&post, no, site) {
                    continue;
                }
                if !self.is_group_uniform_value(c, 32, &mut memo) {
                    return false;
                }
                if seen.insert(b) {
                    work.push(b);
                }
            }
        }
        true
    }

    fn group_barriers(&self, tree: &Tree) -> Vec<(usize, u32)> {
        let waits = |i: u32| self.barrier_mode(i).is_some_and(|mode| mode & WAITS_FOR_GROUP != 0);
        let within = |&b: &usize| self.blocks[b].body.iter().filter(|&&i| waits(i)).map(move |&i| (b, i));
        tree.order.iter().flat_map(within).collect()
    }

    /// Conservative check whether `v` is uniform across the entire thread group (depends only on
    /// constants, `groupId`, constant buffers, non-UAV resource reads of group-uniform inputs,
    /// and pure scalar operations).
    pub(super) fn is_group_uniform_value(&self, v: V, depth: u8, memo: &mut HashMap<V, bool>) -> bool {
        let V::Inst(i) = v else {
            return matches!(v, V::Const(_));
        };
        if let Some(&known) = memo.get(&v) {
            return known;
        }
        let uniform = depth > 0
            && match &self.insts[i as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                    self.is_group_uniform_value(*a, depth - 1, memo)
                        && self.is_group_uniform_value(*b, depth - 1, memo)
                }
                Op::Select(c, a, b) => [*c, *a, *b]
                    .iter()
                    .all(|&x| self.is_group_uniform_value(x, depth - 1, memo)),
                Op::Cast(_, a) | Op::Extract(a, _) => self.is_group_uniform_value(*a, depth - 1, memo),
                Op::Call(f, args) => {
                    let name = self.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or(&self.funcs[*f as usize].name);
                    let family = name.split('.').next().unwrap_or(name);
                    match family {
                        "groupId" => true,
                        "cbufferLoadLegacy"
                        | "annotateHandle"
                        | "createHandleFromBinding"
                        | "createHandleFromHeap"
                        | "getDimensions"
                        | "unary"
                        | "unaryBits"
                        | "binary"
                        | "tertiary"
                        | "quaternary" => args.iter().all(|&x| self.is_group_uniform_value(x, depth - 1, memo)),
                        _ => false,
                    }
                }
                _ => false,
            };
        memo.insert(v, uniform);
        uniform
    }

    fn checked_rewrite(&mut self, rewrite: impl FnOnce(&mut Self) -> bool) -> bool {
        let saved_blocks = self.blocks.clone();
        let saved_insts = self.insts.clone();
        if rewrite(self) {
            true
        } else {
            self.blocks = saved_blocks;
            self.insts = saved_insts;
            false
        }
    }

    fn only_returns(&self, b: usize) -> bool {
        self.blocks[b].phis.is_empty()
            && self.blocks[b].body.is_empty()
            && matches!(self.blocks[b].term, Some(Term::Ret))
    }

    fn split_tail(&mut self, from: usize, at: usize) -> usize {
        let tail = self.new_block();
        let moved = self.blocks[from].body.split_off(at);
        let term = self.blocks[from].term;
        self.blocks[tail].body = moved;
        self.blocks[tail].term = term;
        self.blocks[from].term = Some(Term::Br(tail));
        for &succ in successors(term).iter() {
            for &phi in &self.blocks[succ].phis {
                if let Op::Phi(inc) = &mut self.insts[phi as usize].op {
                    for (_, pred) in inc.iter_mut() {
                        if *pred == from {
                            *pred = tail;
                        }
                    }
                }
            }
        }
        tail
    }

    fn build_def_block(&self) -> Vec<usize> {
        let mut home = vec![usize::MAX; self.insts.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            for &id in block.phis.iter().chain(&block.body) {
                home[id as usize] = b;
            }
        }
        home
    }

    fn walk_idle_threads_to_barriers(&mut self) -> bool {
        let tree = self.dominator_tree();
        let barriers = self.group_barriers(&tree);
        let Some(skip) = self.skip_over_barriers(&tree, &barriers) else {
            return false;
        };
        let mut meetings: Vec<Meeting> = Vec::new();
        for (_, barrier) in barriers {
            let Some(meeting) = self.meeting_at(barrier, meetings.last().map_or(skip.from, |m| m.at)) else {
                return false;
            };
            meetings.push(meeting);
        }
        for n in 0..meetings.len() {
            let next = meetings.get(n + 1).map_or(skip.end, |m| m.at);
            let Meeting { at, running_from, rest, .. } = meetings[n];
            self.terminate(running_from, Term::Br(at));
            self.terminate(at, skip.branch(next, rest));
        }
        let Some(Term::CondBr(_, yes, no)) = self.blocks[skip.from].term else { return false };
        let body = if skip.idle_when { no } else { yes };
        self.terminate(skip.from, skip.branch(meetings[0].at, body));
        self.carry_over_meetings(meetings).is_some() && self.group_barriers_meet()
    }

    fn skip_over_barriers(&self, tree: &Tree, barriers: &[(usize, u32)]) -> Option<Skip> {
        let mut memo = HashMap::new();
        tree.order.iter().find_map(|&from| {
            let Some(Term::CondBr(idle, yes, no)) = self.blocks[from].term else { return None };
            let (end, body, idle_when) = match (self.only_returns(yes), self.only_returns(no)) {
                (true, false) => (yes, no, true),
                (false, true) => (no, yes, false),
                _ => return None,
            };
            let skipped = barriers.iter().all(|&(b, _)| Self::dominates(&tree.idom, body, b));
            (skipped && !self.is_group_uniform_value(idle, 32, &mut memo)).then_some(Skip {
                from,
                idle,
                idle_when,
                end,
            })
        })
    }

    fn meeting_at(&mut self, barrier: u32, idle_from: usize) -> Option<Meeting> {
        let place = |body: &Vec<u32>| body.iter().position(|&i| i == barrier);
        let (running_from, pos) =
            self.blocks.iter().enumerate().find_map(|(b, block)| Some((b, place(&block.body)?)))?;
        let rest = self.split_tail(running_from, pos + 1);
        let at = self.split_tail(running_from, pos);
        Some(Meeting { at, idle_from, running_from, rest })
    }

    fn carry_over_meetings(&mut self, meetings: Vec<Meeting>) -> Option<()> {
        let mut carried = Carried {
            made: vec![Vec::new(); meetings.len()],
            meetings,
            tree: self.dominator_tree(),
            home: self.build_def_block(),
            effects: self.effects(),
            known: HashMap::new(),
        };
        for b in carried.tree.order.clone() {
            for i in self.blocks[b].phis.clone() {
                let Op::Phi(mut inc) = self.insts[i as usize].op.clone() else { return None };
                for (v, p) in &mut inc {
                    *v = carried.seen_at(self, *v, *p)?;
                }
                self.insts[i as usize].op = Op::Phi(inc);
            }
            for i in self.blocks[b].body.clone() {
                let op = carried.reading_at(self, i, b)?;
                self.insts[i as usize].op = op;
            }
            if let Some(Term::CondBr(c, yes, no)) = self.blocks[b].term {
                let c = carried.seen_at(self, c, b)?;
                self.blocks[b].term = Some(Term::CondBr(c, yes, no));
            }
        }
        for (meeting, made) in carried.meetings.iter().zip(carried.made) {
            self.blocks[meeting.rest].body.splice(0..0, made);
        }
        Some(())
    }

    fn made_again(&self, effects: &[Effect], v: V) -> bool {
        match self.op_of(v) {
            Some(Op::Gep(..) | Op::Cast(Cast::Bitcast, _)) => true,
            Some(&Op::Extract(from, _)) => self.made_again(effects, from),
            Some(Op::Call(f, _)) => effects[*f as usize] == Effect::Pure && !self.is_scalar(v),
            _ => false,
        }
    }

    fn is_scalar(&self, v: V) -> bool {
        let ty = &self.types[self.type_of(v).0 as usize];
        matches!(ty, TypeDef::Int(_) | TypeDef::Float)
    }
}

impl Skip {
    fn branch(&self, idle: usize, running: usize) -> Term {
        let (yes, no) = if self.idle_when { (idle, running) } else { (running, idle) };
        Term::CondBr(self.idle, yes, no)
    }
}

impl Carried {
    fn seen_at(&mut self, m: &mut Module, v: V, b: usize) -> Option<V> {
        let V::Inst(d) = v else { return Some(v) };
        if Module::dominates(&self.tree.idom, self.home[d as usize], b) {
            return Some(v);
        }
        let last = self
            .meetings
            .iter()
            .rposition(|meeting| Module::dominates(&self.tree.idom, meeting.rest, b))?;
        self.after(m, d, last)
    }

    fn reading_at(&mut self, m: &mut Module, i: u32, b: usize) -> Option<Op> {
        let mut op = m.insts[i as usize].op.clone();
        let mut reads = Vec::new();
        for_each_operand(&op, |v| reads.push(v));
        for v in &mut reads {
            *v = self.seen_at(m, *v, b)?;
        }
        let mut reads = reads.into_iter();
        map_operands(&mut op, |v| reads.next().unwrap_or(v));
        Some(op)
    }

    fn after(&mut self, m: &mut Module, d: u32, last: usize) -> Option<V> {
        if let Some(&known) = self.known.get(&(d, last)) {
            return Some(known);
        }
        let Meeting { at, idle_from, running_from, rest } = self.meetings[last];
        let ty = m.insts[d as usize].ty;
        let (out, home) = if m.made_again(&self.effects, V::Inst(d)) {
            let op = self.reading_at(m, d, rest)?;
            m.insts.push(Inst { ty, op });
            let i = m.insts.len() as u32 - 1;
            self.made[last].push(i);
            (V::Inst(i), rest)
        } else {
            if !m.is_scalar(V::Inst(d)) {
                return None;
            }
            let running = self.seen_at(m, V::Inst(d), running_from)?;
            let idle = m.undef(ty);
            let phi = m.phi(at, ty);
            m.set_phi(phi, vec![(idle, idle_from), (running, running_from)]);
            (phi, at)
        };
        debug_assert_eq!(out, V::Inst(self.home.len() as u32));
        self.home.push(home);
        self.known.insert((d, last), out);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Attr, Bin, pred};

    #[test]
    fn divergent_early_return_walks_idle_threads_through_group_barrier() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let bar_ty = m.func_ty(void, vec![i32t, i32t]);
        let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);

        let [entry, body, exit] = [(); 3].map(|_| m.new_block());
        let op_tid = m.i32(93);
        let op_bar = m.i32(80);
        let zero = m.i32(0);
        let one = m.i32(1);
        let nine = m.i32(9);
        let lim = m.i32(16);

        let tid = m.call(entry, tid_fn, vec![op_tid, zero]);
        let idle = m.cmp(entry, pred::IUGE, tid, lim);
        m.terminate(entry, Term::CondBr(idle, exit, body));

        let pre = m.bin(body, Bin::Add, tid, one);
        m.call(body, bar_fn, vec![op_bar, nine]);
        let _post = m.bin(body, Bin::Add, pre, one);
        m.terminate(body, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        assert!(!m.group_barriers_meet());
        assert!(m.meet_at_group_barriers());
        assert!(m.group_barriers_meet());
        assert!(!m.meet_at_group_barriers());
    }

    #[test]
    fn group_uniform_early_return_is_left_alone() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let gid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let gid_fn = m.function("dx.op.groupId.i32", gid_ty, Some(Attr::ReadNone), false);
        let bar_ty = m.func_ty(void, vec![i32t, i32t]);
        let bar_fn = m.function("dx.op.barrier", bar_ty, Some(Attr::NoDuplicate), false);

        let [entry, body, exit] = [(); 3].map(|_| m.new_block());
        let (op_gid, zero, op_bar, nine) = (m.i32(94), m.i32(0), m.i32(80), m.i32(9));
        let gid = m.call(entry, gid_fn, vec![op_gid, zero]);
        let skip = m.cmp(entry, pred::EQ, gid, zero);
        m.terminate(entry, Term::CondBr(skip, exit, body));
        m.call(body, bar_fn, vec![op_bar, nine]);
        m.terminate(body, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        assert!(m.group_barriers_meet());
        assert!(!m.meet_at_group_barriers());
    }
}
