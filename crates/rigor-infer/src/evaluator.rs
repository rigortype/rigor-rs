//! The ADR-0047 threaded-scope evaluator core, in shadow.
//!
//! S4 ports the reference `StatementEvaluator`'s straight-line statement
//! threading and branch joins only. No production consumer reads this module;
//! the per-node table exists so the shadow-diff harness can compare the new
//! path with the legacy envs and the pinned oracle.

use std::collections::HashMap;

use rigor_parse::NodeId;

use crate::scope::Scope;

/// `NodeId → Scope` at entry, the port of the reference ScopeIndexer's
/// `on_enter` record. Missing nodes mean the evaluator never entered them;
/// propagation for expression-interior nodes is part of the report harness,
/// not a production fallback.
#[derive(Clone, Debug, Default)]
pub(crate) struct ScopeTable {
    entries: HashMap<NodeId, Scope>,
}

impl ScopeTable {
    pub(crate) fn record(&mut self, node: NodeId, scope: &Scope) {
        self.entries.insert(node, scope.clone());
    }

    pub(crate) fn get(&self, node: NodeId) -> Option<&Scope> {
        self.entries.get(&node)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
