//! Containment queries over a fixed family of byte spans, built once per
//! file instead of scanning the family per query (rigor-rs#1103,
//! rigor-rs#1107). "`o` contains `i`" is `o.0 <= i.0 && i.1 <= o.1` throughout,
//! equal spans included.

use rigor_parse::Span;

/// Whether some span of the family contains a query, in O(log n): the spans
/// sorted by `(start, end)` with the running maximum end, so "some span
/// starting at or before `c.0` ends at or after `c.1`" answers it. Exact for
/// any family, nested or not.
pub(crate) struct SpanCover {
    spans: Vec<Span>,
    max_end: Vec<usize>,
}

impl SpanCover {
    pub(crate) fn new(mut spans: Vec<Span>) -> SpanCover {
        spans.sort_unstable();
        let mut max_end = Vec::with_capacity(spans.len());
        let mut m = 0;
        for s in &spans {
            m = m.max(s.1);
            max_end.push(m);
        }
        SpanCover { spans, max_end }
    }

    /// Some span contains `c` (`s.0 <= c.0 && c.1 <= s.1`).
    pub(crate) fn covers(&self, c: Span) -> bool {
        let le = self.spans.partition_point(|s| s.0 <= c.0);
        le > 0 && self.max_end[le - 1] >= c.1
    }

    /// Some span other than `c` itself contains `c`.
    pub(crate) fn strictly_covers(&self, c: Span) -> bool {
        let lt = self.spans.partition_point(|s| s.0 < c.0);
        if lt > 0 && self.max_end[lt - 1] >= c.1 {
            return true;
        }
        // The spans starting at `c.0`, end-ascending: the last ends furthest.
        let le = self.spans.partition_point(|s| s.0 <= c.0);
        le > lt && self.spans[le - 1].1 > c.1
    }
}

/// Which spans of a family contain a query, answered through a parent
/// forest instead of a scan of the family.
///
/// The forest is only valid for a LAMINAR family: every two spans nest or
/// are disjoint (`a.1 <= b.0`). Syntax-tree spans normally are, but nothing
/// here assumes it. [`SpanForest::new`] checks every pair the sweep meets,
/// and when two spans partly overlap, or the query is empty, the query
/// falls back to the plain scan. Either path returns the same answer.
///
/// Why the forest is exact for a laminar family and a non-empty query `q`:
/// let `L` be the last span, in `(start asc, end desc)` order, that starts
/// at or before `q.0`. A container `C` of `q` starts at or before `q.0`, so
/// it is `L` or comes before it. If `C` is not `L` or one of its ancestors,
/// the sweep popped `C` before reaching `L`. That needs a later span `X`
/// that does not nest in `C`, so `C.1 <= X.0 <= L.0 <= q.0 < q.1 <= C.1`, a
/// contradiction. The containers are therefore the ancestors-or-self of `L`
/// that contain `q`.
///
/// Why the sweep sees every partial overlap: let `A` (sorted first) and `B`
/// partly overlap, so `A.0 <= B.0 < A.1 < B.1`. Popping `A` before `B` takes
/// a span `X` that starts at or after `A.1` and at or before `B.0`, and no
/// such span exists. So `A` is still on the stack when `B` arrives, every
/// span above it nests inside `A` and gets popped, and then `B.0 < A.1`
/// raises the flag.
pub(crate) struct SpanForest {
    /// The family in input order, which the answers index.
    spans: Vec<Span>,
    /// Input indices sorted by `(start asc, end desc, index asc)`.
    order: Vec<u32>,
    /// Per input index, its parent's input index + 1 (0 for a root).
    parent: Vec<u32>,
    /// The sweep found two partly overlapping spans: scan instead.
    overlapping: bool,
}

impl SpanForest {
    pub(crate) fn new(spans: Vec<Span>) -> SpanForest {
        let mut order: Vec<u32> = (0..spans.len() as u32).collect();
        order.sort_unstable_by_key(|&i| {
            let s = spans[i as usize];
            (s.0, std::cmp::Reverse(s.1), i)
        });
        let mut parent = vec![0u32; spans.len()];
        let mut stack: Vec<u32> = Vec::new();
        let mut overlapping = false;
        for &i in &order {
            let cur = spans[i as usize];
            while let Some(&top) = stack.last() {
                let t = spans[top as usize];
                // The sort puts `t.0 <= cur.0`, so `cur.1 <= t.1` nests.
                if cur.1 <= t.1 {
                    break;
                }
                if cur.0 < t.1 {
                    overlapping = true;
                }
                stack.pop();
            }
            parent[i as usize] = stack.last().map_or(0, |&t| t + 1);
            stack.push(i);
        }
        SpanForest { spans, order, parent, overlapping }
    }

    /// The input indices of every span that contains `q`, in input order:
    /// `(0..n).filter(|&i| contains(spans[i], q))`.
    pub(crate) fn containing(&self, q: Span) -> Vec<u32> {
        let contains = |s: Span| s.0 <= q.0 && q.1 <= s.1;
        if self.overlapping || q.0 >= q.1 {
            return (0..self.spans.len() as u32)
                .filter(|&i| contains(self.spans[i as usize]))
                .collect();
        }
        let le = self.order.partition_point(|&i| self.spans[i as usize].0 <= q.0);
        let mut out = Vec::new();
        let mut at = if le == 0 { 0 } else { self.order[le - 1] + 1 };
        while at > 0 {
            let i = at - 1;
            if contains(self.spans[i as usize]) {
                out.push(i);
            }
            at = self.parent[i as usize];
        }
        out.sort_unstable();
        out
    }

    /// The input index of the shortest span containing `q`, the first in
    /// input order among equally short ones: the
    /// `filter(contains).min_by_key(len)` scan's answer.
    pub(crate) fn innermost(&self, q: Span) -> Option<u32> {
        self.containing(q)
            .into_iter()
            .min_by_key(|&i| self.spans[i as usize].1 - self.spans[i as usize].0)
    }

    /// The shortest span containing `q` (see [`SpanForest::innermost`]).
    pub(crate) fn innermost_span(&self, q: Span) -> Option<Span> {
        self.innermost(q).map(|i| self.spans[i as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(spans: &[Span], q: Span) -> Vec<u32> {
        (0..spans.len() as u32)
            .filter(|&i| {
                let s = spans[i as usize];
                s.0 <= q.0 && q.1 <= s.1
            })
            .collect()
    }

    /// Every query over `0..=hi` agrees with the scan, laminar or not.
    fn agrees(spans: &[Span], hi: usize) {
        let forest = SpanForest::new(spans.to_vec());
        let cover = SpanCover::new(spans.to_vec());
        for a in 0..=hi {
            for b in a..=hi {
                let q = (a, b);
                let want = scan(spans, q);
                assert_eq!(forest.containing(q), want, "{spans:?} {q:?}");
                let inner = want
                    .iter()
                    .copied()
                    .min_by_key(|&i| spans[i as usize].1 - spans[i as usize].0);
                assert_eq!(forest.innermost(q), inner, "{spans:?} {q:?}");
                assert_eq!(cover.covers(q), !want.is_empty(), "{spans:?} {q:?}");
                let strict = want.iter().any(|&i| spans[i as usize] != q);
                assert_eq!(cover.strictly_covers(q), strict, "{spans:?} {q:?}");
            }
        }
    }

    #[test]
    fn laminar_family_matches_scan() {
        // Nested, abutting, duplicated and empty spans.
        let spans = vec![(0, 20), (2, 8), (8, 12), (2, 8), (3, 3), (12, 12), (14, 20), (15, 16)];
        agrees(&spans, 21);
        assert!(!SpanForest::new(spans).overlapping);
    }

    #[test]
    fn overlapping_family_falls_back_to_scan() {
        let spans = vec![(0, 10), (5, 15), (6, 7), (12, 20)];
        agrees(&spans, 21);
        assert!(SpanForest::new(spans).overlapping);
    }

    #[test]
    fn empty_family() {
        agrees(&[], 3);
    }
}
