//! Driver workarounds for AMD Radeon (`amdxc64.dll`) DXIL compilation.
//! Adapted from iceboerg00/larp-amd 5414ec2, LeagueRaINi larp-amd #1026,
//! hodenbaer #1489 (44b30536), and kazin1898/Larp-Navi (GPL-3.0-or-later).
//!
//! Strictly gated to AMD hosts (`LARP_AMD_BRANCHES`, default on for AMD, off
//! for NVIDIA/Intel) so non-AMD DXIL output stays bit-for-bit identical:
//! - `branch_on_plain_conditions`: rewrites `br i1 (not c), t, f` (for both
//!   `xor c, true` and `select c, false, true`, including nested negations) to
//!   `br i1 c, f, t`. CFG edges and phi predecessors stay identical.
//! - `fold_ped_search`: strictly scoped to skinning shader `dd24ff46af3ae6ee`
//!   on AMD so RDNA drivers do not take the wrong side of the repeated count test.

use super::{Bin, Module, Op, Term, V, pred};

pub(super) const PED_SKINNING_HASH: u64 = 0xdd24ff46af3ae6ee;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct AmdBranches {
    pub plain_branches: bool,
    pub ped_search: bool,
}

impl AmdBranches {
    #[cfg(test)]
    pub(super) fn for_shader(amd: bool, hash: u64) -> Self {
        Self::for_host(amd, amd, hash)
    }

    pub(super) fn for_host(plain_branches: bool, amd: bool, hash: u64) -> Self {
        Self {
            plain_branches,
            ped_search: amd && hash == PED_SKINNING_HASH,
        }
    }
}

impl Module {
    /// Recognizes boolean negations (`xor i1 c, true` or `select i1 c, false, true`)
    /// for AMD branch normalization without altering non-AMD `bool_not` behavior.
    fn bool_not_amd(&self, v: V) -> Option<V> {
        let V::Inst(xi) = v else { return None };
        let is = |x: V, bit: u64| self.int_k(x) == Some((1, bit));
        match self.insts[xi as usize].op {
            Op::Select(c, t, f) if is(t, 0) && is(f, 1) => Some(c),
            Op::Bin(Bin::Xor, x, y) if is(y, 1) => Some(x),
            Op::Bin(Bin::Xor, x, y) if is(x, 1) => Some(y),
            _ => None,
        }
    }

    /// AMD's Windows driver compiler (`amdxc64`) can miscompile or crash on a
    /// branch consuming a negation (`xor i1 c, true` or `select i1 c, false, true`).
    /// Swapping destinations once per negation keeps CFG edges and phi predecessors
    /// identical; unreachable cyclic negations are left untouched.
    pub(super) fn branch_on_plain_conditions(&mut self) -> bool {
        let mut changed = false;
        let mut seen = Vec::new();
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c0, t0, f0)) = self.blocks[b].term else {
                continue;
            };
            if t0 == f0 {
                continue;
            }
            let (mut c, mut t, mut f) = (c0, t0, f0);
            let mut flipped = false;
            seen.clear();
            while let Some(inner) = self.bool_not_amd(c) {
                if inner == c || seen.contains(&inner) {
                    c = c0;
                    t = t0;
                    f = f0;
                    flipped = false;
                    break;
                }
                seen.push(c);
                c = inner;
                std::mem::swap(&mut t, &mut f);
                flipped = true;
            }
            if flipped {
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
                changed = true;
            }
        }
        changed
    }

    /// Folds the repeated `count == 0` test after a record search in skinning
    /// shader `dd24ff46af3ae6ee` on AMD. Keeps the skip edge into `join` intact
    /// so `REUSE` does not share divergent handles across the join.
    pub(super) fn fold_ped_search(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let compare = |test: V, k: u32| {
            let V::Inst(i) = test else { return None };
            let Op::Cmp(op, a, b) = self.insts[i as usize].op else {
                return None;
            };
            if !matches!(op, pred::EQ | pred::NE) {
                return None;
            }
            let constant = Some((32, u64::from(k)));
            if self.int_k(a) == constant {
                Some((b, op == pred::EQ))
            } else if self.int_k(b) == constant {
                Some((a, op == pred::EQ))
            } else {
                None
            }
        };
        for &join in &tree.order {
            let Some(Term::CondBr(test, yes, no)) = self.blocks[join].term else {
                continue;
            };
            let Some((V::Inst(phi), equal)) = compare(test, u32::MAX) else {
                continue;
            };
            let found = if equal { no } else { yes };
            if yes == no
                || found == 0
                || tree.preds[found][..] != [join]
                || !self.blocks[join].phis.contains(&phi)
            {
                continue;
            }
            let Op::Phi(incoming) = &self.insts[phi as usize].op else {
                continue;
            };
            let missing = |v| self.int_k(v) == Some((32, u64::from(u32::MAX)));
            if !incoming.iter().any(|&(v, _)| missing(v))
                || incoming.len() != tree.preds[join].len()
                || incoming
                    .iter()
                    .any(|&(_, from)| !tree.preds[join].contains(&from))
                || tree.preds[join]
                    .iter()
                    .any(|p| !incoming.iter().any(|(_, from)| from == p))
            {
                continue;
            }
            let Some(mut arm) = incoming
                .iter()
                .filter_map(|&(v, from)| (!missing(v)).then_some(from))
                .reduce(|a, b| tree.common(a, b))
            else {
                continue;
            };
            while arm != 0 {
                if let [first] = tree.preds[arm][..]
                    && Self::dominates(&tree.idom, first, join)
                    && !Self::dominates(&tree.idom, arm, join)
                    && let Some(Term::CondBr(c, t, f)) = self.blocks[first].term
                    && t != f
                    && let Some((V::Inst(_), empty)) = compare(c, 0)
                    && arm == (if empty { f } else { t })
                    && let Some((again, t, f)) =
                        tree.order.iter().find_map(|&b| match self.blocks[b].term {
                            Some(Term::CondBr(test, t, f))
                                if test == c && t != f && Self::dominates(&tree.idom, found, b) =>
                            {
                                Some((b, t, f))
                            }
                            _ => None,
                        })
                {
                    let known = self.bool(!empty);
                    self.blocks[again].term = Some(Term::CondBr(known, t, f));
                    return true;
                }
                arm = tree.idom[arm];
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FACTS, FOLD};
    use super::*;
    use crate::emit::bitcode::{Attr, Bin};

    #[test]
    fn amd_branches_flips_xor_and_select_negations_and_leaves_non_amd_untouched() {
        let build = |use_select: bool| {
            let mut m = Module::default();
            let i32t = m.int(32);
            let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
            let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
            let [entry, yes, no] = [(); 3].map(|_| m.new_block());
            let (op, zero) = (m.i32(93), m.i32(0));
            let v = m.call(entry, tid_fn, vec![op, zero]);
            let cond = m.cmp(entry, pred::EQ, v, zero);
            let neg = if use_select {
                let f = m.bool(false);
                let t = m.bool(true);
                m.select(entry, cond, f, t)
            } else {
                let t = m.bool(true);
                m.bin(entry, Bin::Xor, cond, t)
            };
            m.terminate(entry, Term::CondBr(neg, yes, no));
            m.terminate(yes, Term::Ret);
            m.terminate(no, Term::Ret);
            (m, cond, yes, no)
        };

        for use_select in [false, true] {
            let (mut m, cond, yes, no) = build(use_select);
            assert!(m.branch_on_plain_conditions());
            assert!(matches!(m.blocks[0].term, Some(Term::CondBr(c, t, f)) if c == cond && t == no && f == yes));
            assert!(!m.branch_on_plain_conditions());
        }

        // Non-AMD gate must leave both flags false.
        let non_amd = AmdBranches::for_shader(false, PED_SKINNING_HASH);
        assert!(!non_amd.plain_branches && !non_amd.ped_search);
        let amd_ped = AmdBranches::for_shader(true, PED_SKINNING_HASH);
        assert!(amd_ped.plain_branches && amd_ped.ped_search);
        let amd_other = AmdBranches::for_shader(true, 0x1234);
        assert!(amd_other.plain_branches && !amd_other.ped_search);
    }

    #[test]
    fn fold_ped_search_only_folds_matching_repeated_count_test() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
        let void_ty = m.void();
        let barrier_ty = m.func_ty(void_ty, vec![i32t, i32t]);
        let barrier_fn = m.function("dx.op.barrier", barrier_ty, Some(Attr::NoUnwind), false);
        let [entry, skip, search, join, body, skip2, work, exit] = [(); 8].map(|_| m.new_block());
        let (op_tid, op_bar, zero, one, none) = (
            m.i32(93),
            m.i32(80),
            m.i32(0),
            m.i32(1),
            m.i32(u32::MAX),
        );
        let count = m.call(entry, tid_fn, vec![op_tid, zero]);
        let empty = m.cmp(entry, pred::EQ, count, zero);
        m.terminate(entry, Term::CondBr(empty, skip, search));
        m.terminate(skip, Term::Br(join));
        let found = m.bin(search, Bin::Add, count, one);
        m.terminate(search, Term::Br(join));
        let record = m.phi(join, i32t);
        m.set_phi(record, vec![(none, skip), (found, search)]);
        let some = m.cmp(join, pred::NE, none, record);
        m.terminate(join, Term::CondBr(some, body, exit));
        m.bin(body, Bin::Add, record, one);
        m.terminate(body, Term::CondBr(empty, skip2, work));
        m.terminate(skip2, Term::Br(exit));
        m.call(work, barrier_fn, vec![op_bar, one]);
        m.terminate(work, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        // Direct pass folds the repeated `count == 0` test in `body` to constant `false`.
        assert!(m.fold_ped_search());
        assert!(matches!(
            m.blocks[body].term,
            Some(Term::CondBr(k, t, f)) if m.int_k(k) == Some((1, 0)) && t == skip2 && f == work
        ));
        // Full FACTS|FOLD optimisation prunes `skip2` as unreachable and keeps the barrier path.
        m.optimise_with_branches(FACTS | FOLD, AmdBranches::for_shader(true, PED_SKINNING_HASH));
        let reached = m.reached();
        assert!(!reached[skip2], "skip2 must be unreachable after folding repeated count test");
        assert!(reached[body], "body must remain reachable");
    }
}
