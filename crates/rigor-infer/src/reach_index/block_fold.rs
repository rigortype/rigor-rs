//! Syntax-only candidates for the block-fold queries (rigor-rs#729). Keep
//! the span predicates of the old arena scans: in particular, a call's
//! jump boundary is its literal BLOCK span, not the whole call's span.

use rigor_parse::{Node, NodeId, Span, StatementsKind};

use super::contains;

#[derive(Clone, Copy)]
pub(crate) enum FoldWrite {
    /// A plain local write can be replayed, depending on the body and env.
    Local(NodeId),
    /// An unmodelled write or binding, regardless of the env.
    Unmodelled,
    /// A shape mutator or setter, if its receiver contains a binding read.
    Mutation(NodeId),
}

/// Recorded in the shared reach-index pass, then sorted by candidate start.
#[derive(Default)]
pub(crate) struct BlockFoldSites {
    boundaries: Vec<(Span, ())>,
    jumps: Vec<(Span, NodeId)>,
    inert: Vec<(Span, ())>,
    writes: Vec<(Span, FoldWrite)>,
    binding_reads: Vec<(Span, ())>,
}

impl BlockFoldSites {
    pub(super) fn record(&mut self, id: NodeId, node: &Node) {
        match node {
            Node::Call {
                block_span,
                receiver,
                method,
                span,
                ..
            } => {
                if let Some(block) = block_span {
                    self.boundaries.push((*block, ()));
                }
                if let Some(receiver) =
                    receiver.filter(|_| is_setter_call(method) || crate::is_shape_mutator(method))
                {
                    self.writes.push((*span, FoldWrite::Mutation(receiver)));
                }
            }
            Node::Lambda { span, .. }
            | Node::Definition { span, .. }
            | Node::ClassDef { span, .. }
            | Node::ModuleDef { span, .. } => self.boundaries.push((*span, ())),
            Node::Loop { span, .. } => {
                self.boundaries.push((*span, ()));
                self.writes.push((*span, FoldWrite::Unmodelled));
            }
            Node::Other {
                span,
                jump: Some(_),
            }
            | Node::Statements {
                span,
                kind: StatementsKind::Jump(_),
                ..
            } => {
                self.jumps.push((*span, id));
            }
            Node::Statements {
                span,
                kind: StatementsKind::Inert,
                ..
            } => {
                self.inert.push((*span, ()));
            }
            Node::LocalVariableWrite { span, .. } => {
                self.writes.push((*span, FoldWrite::Local(id)));
            }
            Node::LocalVariableOpWrite { span, .. }
            | Node::MultiWrite { span, .. }
            | Node::IndexWrite { span, .. }
            | Node::AttrWrite { span, .. }
            | Node::VariableWrite { span, .. }
            | Node::InstanceVariableWrite { span, .. }
            | Node::ConstantWrite { span, .. }
            | Node::UnmodeledWrite { span, .. } => {
                self.writes.push((*span, FoldWrite::Unmodelled));
            }
            Node::BeginRescue { clauses, span, .. }
                if clauses.iter().any(|c| c.bound_name.is_some()) =>
            {
                self.writes.push((*span, FoldWrite::Unmodelled));
            }
            Node::LocalVariableRead { span, .. }
            | Node::VariableRead { span, .. }
            | Node::ConstantRead { span, .. } => self.binding_reads.push((*span, ())),
            _ => {}
        }
    }

    pub(super) fn sort(&mut self) {
        self.boundaries.sort_unstable_by_key(|&(span, ())| span.0);
        // Preserve the old stable start sort's arena-order tie break.
        self.jumps.sort_unstable_by_key(|&(span, id)| (span.0, id));
        self.inert.sort_unstable_by_key(|&(span, ())| span.0);
        self.writes.sort_unstable_by_key(|&(span, _)| span.0);
        self.binding_reads
            .sort_unstable_by_key(|&(span, ())| span.0);
    }

    /// Full-span-contained jumps in source order, excluding nested jump
    /// boundaries. The caller still checks the AST-wide inert-carrier gate.
    pub(crate) fn jumps(&self, block: Span) -> impl Iterator<Item = (Span, NodeId)> + '_ {
        let boundaries = contained_sites(&self.boundaries, block)
            .map(|(span, ())| span)
            .filter(move |&span| span != block);
        outside_barriers(contained_sites(&self.jumps, block), boundaries)
            .filter(move |&(span, _)| span != block)
    }

    /// Writes in the block, except contents of inert carriers that are
    /// THEMSELVES in the block. An enclosing inert carrier doesn't qualify.
    pub(crate) fn writes(&self, block: Span) -> impl Iterator<Item = (Span, FoldWrite)> + '_ {
        let inert = contained_sites(&self.inert, block).map(|(span, ())| span);
        outside_barriers(contained_sites(&self.writes, block), inert)
    }

    /// Only reads contained by the receiver count, including a read at
    /// the receiver's exact span. A read in an argument (`[].push(x)`) or
    /// a longer constant path starting at the same byte does not count.
    pub(crate) fn receiver_reads_binding(&self, receiver: Span) -> bool {
        contained_sites(&self.binding_reads, receiver)
            .next()
            .is_some()
    }
}

/// Both endpoints must be inside `outer`. The inclusive upper start bound
/// also admits a zero-width candidate exactly at `outer.1`, as the scan did.
fn contained_sites<T: Copy>(
    sites: &[(Span, T)],
    outer: Span,
) -> impl Iterator<Item = (Span, T)> + '_ {
    let lo = sites.partition_point(|&(span, _)| span.0 < outer.0);
    let hi = sites.partition_point(|&(span, _)| span.0 <= outer.1);
    sites[lo..hi.max(lo)]
        .iter()
        .copied()
        .filter(move |&(span, _)| contains(outer, span))
}

/// For each candidate, the maximum end among barriers starting at or
/// before its start is enough to test containment. Both inputs are sorted
/// by start, so the barriers are visited at most once, not once per site.
fn outside_barriers<T>(
    sites: impl Iterator<Item = (Span, T)>,
    barriers: impl Iterator<Item = Span>,
) -> impl Iterator<Item = (Span, T)> {
    let mut barriers = barriers.peekable();
    let mut max_end: Option<usize> = None;
    sites.filter(move |&(span, _)| {
        while let Some((_, end)) = barriers.next_if(|&(start, _)| start <= span.0) {
            max_end = Some(max_end.map_or(end, |old| old.max(end)));
        }
        max_end.is_none_or(|end| end < span.1)
    })
}

/// `foo=` and `[]=` qualify, but not a comparison or match operator.
fn is_setter_call(method: &str) -> bool {
    method.ends_with('=')
        && !matches!(
            method,
            "==" | "!=" | "<=" | ">=" | "=~" | "!~" | "<=>" | "===" | "="
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_and_barrier_scan_preserve_inclusive_containment() {
        let sites = [((6, 12), 1), ((11, 12), 2), ((19, 21), 3), ((20, 20), 4)];
        let barriers = [((0, 25), ()), ((6, 11), ()), ((9, 18), ()), ((21, 24), ())];
        let outer = (5, 20);
        let within = contained_sites(&sites, outer);
        let nested = contained_sites(&barriers, outer).map(|(span, ())| span);
        let kept: Vec<_> = outside_barriers(within, nested).map(|(_, id)| id).collect();
        // Neither the *enclosing* barrier nor the one starting after (6, 12)
        // hides 1; (9, 18) hides 2; 3 crosses the end; 4 is inside by equality.
        assert_eq!(kept, [1, 4]);
    }
}
