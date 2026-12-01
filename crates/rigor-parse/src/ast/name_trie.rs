//! [`NameTrie`] — a prefix-closed set of `::`-joined constant names, stored
//! one SEGMENT per edge (rigor-rs#914).
//!
//! The name censuses that insert every enclosing prefix of a declared name —
//! the file's declared-name census (`add_declared_name`, both
//! [`super::AncestryFacts::declared_names`] and the source index's copy) and
//! `discovered_classes`' `synthesize_namespace_prefixes` replay — stored each
//! prefix as its own hashed string. A depth-d `class A::…::A` header
//! has d prefixes averaging d/2 segments, so the string sets hashed O(d²)
//! bytes (about half of a 20k-deep `sig-gen` run). A trie stores each
//! prefix as one node under its parent and hashes only the new segment, so
//! the census is linear in the segments written.
//!
//! Membership is EXACT against the string set it replaces: a name is split
//! on `"::"` both when inserted and when queried, and `split`/`join` with a
//! fixed separator round-trip (`s.split("::").join("::") == s`), so two
//! strings walk the same path iff they are equal. A node is a member only
//! once a name ending at it (or below it) is inserted — a walk may create
//! an interior node first (the census carries the node of a lexical prefix
//! it has not declared yet), and membership is then filled upward on the
//! next insert below it, keeping the set prefix-closed like the per-level
//! inserts it replaces.

use std::collections::HashMap;

/// A node id; [`NameTrie::ROOT`] is the empty prefix and is never a member.
pub type NameNode = u32;

#[derive(Clone, Debug)]
pub struct NameTrie {
    /// `children[n]`: segment → child node.
    children: Vec<HashMap<Box<str>, NameNode>>,
    /// `parent[n]`; the root is its own parent.
    parent: Vec<NameNode>,
    /// Whether node `n`'s name is in the set.
    member: Vec<bool>,
}

impl Default for NameTrie {
    fn default() -> Self {
        Self {
            children: vec![HashMap::default()],
            parent: vec![Self::ROOT],
            member: vec![false],
        }
    }
}

impl NameTrie {
    pub const ROOT: NameNode = 0;

    /// The node `segs` names below `node`, created (as a non-member) where
    /// missing. Zero segments answer `node` itself.
    pub fn node_under<'a>(
        &mut self,
        mut node: NameNode,
        segs: impl IntoIterator<Item = &'a str>,
    ) -> NameNode {
        for seg in segs {
            node = match self.children[node as usize].get(seg) {
                Some(&child) => child,
                None => {
                    let child = self.member.len() as NameNode;
                    self.children.push(HashMap::default());
                    self.parent.push(node);
                    self.member.push(false);
                    self.children[node as usize].insert(seg.into(), child);
                    child
                }
            };
        }
        node
    }

    /// Insert the name `segs` spells below `node`, together with every
    /// enclosing prefix (the census is prefix-closed); answers its node.
    /// Zero segments below the root insert nothing.
    pub fn insert_under<'a>(
        &mut self,
        node: NameNode,
        segs: impl IntoIterator<Item = &'a str>,
    ) -> NameNode {
        let end = self.node_under(node, segs);
        // Mark upward until an existing member: a member's prefixes are
        // already members, so each node is marked at most once overall.
        let mut n = end;
        while n != Self::ROOT && !self.member[n as usize] {
            self.member[n as usize] = true;
            n = self.parent[n as usize];
        }
        end
    }

    /// Insert `name` and every enclosing `::` prefix of it.
    pub fn insert(&mut self, name: &str) -> NameNode {
        self.insert_under(Self::ROOT, name.split("::"))
    }

    /// Whether `name` is in the set — exactly the `HashSet<String>` answer
    /// for the same inserts.
    pub fn contains(&self, name: &str) -> bool {
        let mut node = Self::ROOT;
        for seg in name.split("::") {
            match self.children[node as usize].get(seg) {
                Some(&child) => node = child,
                None => return false,
            }
        }
        self.member[node as usize]
    }

    /// Whether the subtree under `node` holds any member.
    fn has_member_under(&self, node: NameNode) -> bool {
        let mut stack = vec![node];
        while let Some(n) = stack.pop() {
            if self.member[n as usize] {
                return true;
            }
            stack.extend(self.children[n as usize].values().copied());
        }
        false
    }
}

/// SET equality — the same member names, whatever order built the tries
/// (node ids differ with insertion order; non-member interior nodes are
/// invisible).
impl PartialEq for NameTrie {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(Self::ROOT, Self::ROOT)];
        while let Some((a, b)) = stack.pop() {
            if self.member[a as usize] != other.member[b as usize] {
                return false;
            }
            let (ca, cb) = (&self.children[a as usize], &other.children[b as usize]);
            for (seg, &x) in ca {
                match cb.get(seg) {
                    Some(&y) => stack.push((x, y)),
                    None if self.has_member_under(x) => return false,
                    None => {}
                }
            }
            for (seg, &y) in cb {
                if !ca.contains_key(seg) && other.has_member_under(y) {
                    return false;
                }
            }
        }
        true
    }
}
impl Eq for NameTrie {}

#[cfg(test)]
mod tests {
    use super::NameTrie;
    use std::collections::HashSet;

    /// The string-set oracle: every `::` prefix of `name`, joined.
    fn oracle_insert(set: &mut HashSet<String>, name: &str) {
        let segs: Vec<&str> = name.split("::").collect();
        for i in 1..=segs.len() {
            set.insert(segs[..i].join("::"));
        }
    }

    #[test]
    fn membership_matches_the_prefix_string_set() {
        let names = [
            "A::B::C",
            "A::D",
            "",
            "::X",
            "Y::",
            "P::::Q",
            "Café::Bär",
            "A",
        ];
        let probes = [
            "A", "A::B", "A::B::C", "A::B::C::D", "A::D", "B", "", "::", "::X", "X", "Y",
            "Y::", "Y::::", "P", "P::", "P::::Q", "P::Q", "Café", "Café::Bär", "Bär", ":",
            "A:", "A::B:",
        ];
        let mut trie = NameTrie::default();
        let mut oracle = HashSet::new();
        for (i, name) in names.iter().enumerate() {
            trie.insert(name);
            oracle_insert(&mut oracle, name);
            for p in probes {
                assert_eq!(trie.contains(p), oracle.contains(p), "after insert #{i}: {p:?}");
            }
        }
    }

    #[test]
    fn interior_nodes_join_only_once_inserted_below() {
        let mut trie = NameTrie::default();
        let lexical = trie.node_under(NameTrie::ROOT, ["M", "N"]);
        assert!(!trie.contains("M"));
        assert!(!trie.contains("M::N"));
        // Zero segments below a non-root node: marks that node (and up).
        let same = trie.insert_under(lexical, std::iter::empty());
        assert_eq!(same, lexical);
        assert!(trie.contains("M::N") && trie.contains("M"));
        let mut trie = NameTrie::default();
        let lexical = trie.node_under(NameTrie::ROOT, ["M", "N"]);
        trie.insert_under(lexical, ["K"]);
        assert!(trie.contains("M") && trie.contains("M::N") && trie.contains("M::N::K"));
        assert!(!trie.contains("K") && !trie.contains("N"));
        // Zero segments at the root insert nothing.
        let mut trie = NameTrie::default();
        trie.insert_under(NameTrie::ROOT, std::iter::empty());
        assert!(!trie.contains(""));
    }

    #[test]
    fn equality_is_set_equality() {
        let mut a = NameTrie::default();
        a.insert("A::B");
        a.insert("C");
        let mut b = NameTrie::default();
        b.insert("C");
        b.insert("A::B");
        b.insert("A");
        assert_eq!(a, b);
        // A dangling non-member interior node is invisible.
        b.node_under(NameTrie::ROOT, ["Z", "Y"]);
        assert_eq!(a, b);
        b.insert("A::D");
        assert_ne!(a, b);
        assert_ne!(NameTrie::default(), a);
        assert_eq!(NameTrie::default(), NameTrie::default());
    }
}
