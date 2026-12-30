//! Lower a `defined?` operand into a refine-scan-only tree
//! (`Node::RefineOnly`, rigor-rs#1356). The reference's census walk
//! (`ScopeIndexer#census_scan`) does not prune `DefinedNode`, so a `:refine`
//! literal or a `send(:refine, …)` / block-pass `refine` under `defined?`
//! still charges its targets-wildcard. The check-rule walk prunes the
//! operand (upstream #318), so these nodes live in a variant no rule or
//! inference pass matches — only `source_index::refine_walk` reads them.

use crate::ast::constant_path;
use crate::ruby_prism::{Node as PrismNode, Visit};

use super::{constant_list_names, constant_string, span_of, Builder, Node, NodeId};
use crate::ast::{RefineOnlyDefReceiver, RefineOnlyKind, RefineOnlyScope};

/// Every direct Prism child node, in field order.
fn direct_children<'pr>(node: &PrismNode<'pr>) -> Vec<PrismNode<'pr>> {
    struct Children<'pr> {
        depth: usize,
        out: Vec<PrismNode<'pr>>,
    }
    impl<'pr> Visit<'pr> for Children<'pr> {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            if self.depth == 1 {
                self.out.push(node);
            }
            self.depth += 1;
        }
        fn visit_branch_node_leave(&mut self) {
            self.depth -= 1;
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            if self.depth == 1 {
                self.out.push(node);
            }
            self.depth += 1;
        }
        fn visit_leaf_node_leave(&mut self) {
            self.depth -= 1;
        }
    }
    let mut children = Children {
        depth: 0,
        out: Vec::new(),
    };
    children.visit(node);
    children.out
}

impl<'src> Builder<'src> {
    /// Lower a `defined?` operand's refine-relevant syntax. Flattens a
    /// `StatementsNode` into its statements so callers can splice it into a
    /// carrier body.
    pub(super) fn lower_refine_only_body(&mut self, node: Option<&PrismNode<'_>>) -> Vec<NodeId> {
        match node {
            None => Vec::new(),
            Some(n) => {
                if let Some(stmts) = n.as_statements_node() {
                    stmts
                        .body()
                        .iter()
                        .map(|s| self.lower_refine_only_node(&s))
                        .collect()
                } else {
                    vec![self.lower_refine_only_node(n)]
                }
            }
        }
    }

    /// Lower one Prism node into a refine-scan-only node (or wrapper).
    pub(super) fn lower_refine_only_node(&mut self, node: &PrismNode<'_>) -> NodeId {
        let span = span_of(&node.location());
        if let Some(sym) = node.as_symbol_node() {
            let value = String::from_utf8_lossy(sym.unescaped()).into_owned();
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Symbol { value },
                span,
            });
        }
        if let Some(s) = node.as_string_node() {
            let value = String::from_utf8_lossy(s.unescaped()).into_owned();
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::StringLit { value },
                span,
            });
        }
        if let Some(interp) = node.as_interpolated_string_node() {
            let parts: Vec<NodeId> = interp
                .parts()
                .iter()
                .map(|p| self.lower_refine_only_node(&p))
                .collect();
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::InterpolatedString { parts },
                span,
            });
        }
        if let Some(cr) = node.as_constant_read_node() {
            let name = constant_string(cr.name().as_slice());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Constant {
                    name,
                    rooted: false,
                    dynamic_base: false,
                    self_anchored: false,
                },
                span,
            });
        }
        if node.as_constant_path_node().is_some() {
            let name = constant_path::qualified_name(node).unwrap_or_default();
            let dynamic_base = constant_path::qualified_name_or_nil(node).is_none();
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Constant {
                    name,
                    rooted: constant_path::rooted(node),
                    dynamic_base,
                    self_anchored: constant_path::self_anchored(node),
                },
                span,
            });
        }
        if node.as_self_node().is_some() {
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::SelfExpr,
                span,
            });
        }
        if let Some(hash) = node.as_hash_node() {
            let mut elements = Vec::new();
            let mut assoc_keys = Vec::new();
            for el in hash.elements().iter() {
                if let Some(assoc) = el.as_assoc_node() {
                    let key = self.lower_refine_only_node(&assoc.key());
                    assoc_keys.push(key);
                    elements.push(key);
                    elements.push(self.lower_refine_only_node(&assoc.value()));
                } else {
                    elements.push(self.lower_refine_only_node(&el));
                }
            }
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Hash {
                    elements,
                    assoc_keys,
                },
                span,
            });
        }
        if let Some(hash) = node.as_keyword_hash_node() {
            let mut elements = Vec::new();
            let mut assoc_keys = Vec::new();
            for el in hash.elements().iter() {
                if let Some(assoc) = el.as_assoc_node() {
                    let key = self.lower_refine_only_node(&assoc.key());
                    assoc_keys.push(key);
                    elements.push(key);
                    elements.push(self.lower_refine_only_node(&assoc.value()));
                } else {
                    elements.push(self.lower_refine_only_node(&el));
                }
            }
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Hash {
                    elements,
                    assoc_keys,
                },
                span,
            });
        }
        if let Some(w) = node.as_local_variable_write_node() {
            let value = self.lower_refine_only_node(&w.value());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::LocalWrite {
                    name: constant_string(w.name().as_slice()),
                    value: Some(value),
                },
                span,
            });
        }
        if let Some(w) = node.as_local_variable_operator_write_node() {
            let value = self.lower_refine_only_node(&w.value());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::LocalWrite {
                    name: constant_string(w.name().as_slice()),
                    value: Some(value),
                },
                span,
            });
        }
        if let Some(w) = node.as_local_variable_or_write_node() {
            let value = self.lower_refine_only_node(&w.value());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::LocalWrite {
                    name: constant_string(w.name().as_slice()),
                    value: Some(value),
                },
                span,
            });
        }
        if let Some(w) = node.as_local_variable_and_write_node() {
            let value = self.lower_refine_only_node(&w.value());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::LocalWrite {
                    name: constant_string(w.name().as_slice()),
                    value: Some(value),
                },
                span,
            });
        }
        if let Some(t) = node.as_local_variable_target_node() {
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::LocalWrite {
                    name: constant_string(t.name().as_slice()),
                    value: None,
                },
                span,
            });
        }
        if let Some(call) = node.as_call_node() {
            let receiver = call.receiver().map(|r| self.lower_refine_only_node(&r));
            let method = constant_string(call.name().as_slice());
            let args: Vec<NodeId> = call
                .arguments()
                .map(|a| {
                    a.arguments()
                        .iter()
                        .map(|arg| self.lower_refine_only_node(&arg))
                        .collect()
                })
                .unwrap_or_default();
            let mut block_body = Vec::new();
            let mut block_param_defaults = Vec::new();
            let mut block_locals = Vec::new();
            let mut has_block = false;
            let mut block_span = None;
            if let Some(b) = call.block() {
                has_block = true;
                if let Some(bn) = b.as_block_node() {
                    block_span = Some(span_of(&bn.location()));
                    block_locals = constant_list_names(&bn.locals());
                    if let Some(params) = bn.parameters() {
                        if let Some(bp) = params.as_block_parameters_node() {
                            if let Some(p) = bp.parameters() {
                                for opt in p.optionals().iter() {
                                    if let Some(o) = opt.as_optional_parameter_node() {
                                        block_param_defaults
                                            .push(self.lower_refine_only_node(&o.value()));
                                    }
                                }
                                for kw in p.keywords().iter() {
                                    if let Some(o) = kw.as_optional_keyword_parameter_node() {
                                        block_param_defaults
                                            .push(self.lower_refine_only_node(&o.value()));
                                    }
                                }
                            }
                        }
                    }
                    block_body = self.lower_refine_only_body(bn.body().as_ref());
                } else if let Some(ba) = b.as_block_argument_node() {
                    if let Some(e) = ba.expression() {
                        block_body.push(self.lower_refine_only_node(&e));
                    }
                }
            }
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Call {
                    receiver,
                    method,
                    args,
                    block_body,
                    block_param_defaults,
                    block_locals,
                    has_block,
                    block_span,
                },
                span,
            });
        }
        if let Some(def) = node.as_def_node() {
            let receiver = match def.receiver() {
                None => RefineOnlyDefReceiver::Instance,
                Some(r) if r.as_self_node().is_some() => RefineOnlyDefReceiver::SelfReceiver,
                Some(r) => RefineOnlyDefReceiver::Other {
                    receiver_def_name: Some(constant_string(def.name().as_slice())),
                    def_receiver_path: constant_path::qualified_name(&r).filter(|p| !p.is_empty()),
                },
            };
            let mut param_defaults = Vec::new();
            if let Some(params) = def.parameters() {
                for opt in params.optionals().iter() {
                    if let Some(o) = opt.as_optional_parameter_node() {
                        param_defaults.push(self.lower_refine_only_node(&o.value()));
                    }
                }
                for kw in params.keywords().iter() {
                    if let Some(o) = kw.as_optional_keyword_parameter_node() {
                        param_defaults.push(self.lower_refine_only_node(&o.value()));
                    }
                }
            }
            let body = self.lower_refine_only_body(def.body().as_ref());
            let name = constant_string(def.name().as_slice());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Scope {
                    scope: RefineOnlyScope::Def { name, receiver },
                    operand: None,
                    body,
                    param_defaults,
                    locals: Vec::new(),
                },
                span,
            });
        }
        if let Some(class) = node.as_class_node() {
            let module_superclass = class.superclass().is_some_and(|s| {
                (s.as_constant_read_node().is_some()
                    || s.as_constant_path_node()
                        .is_some_and(|cp| cp.parent().is_none()))
                    && super::constant_node_name(&s).as_deref() == Some("Module")
            });
            let operand = class
                .superclass()
                .map(|s| self.lower_refine_only_node(&s));
            let body = self.lower_refine_only_body(class.body().as_ref());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Scope {
                    scope: RefineOnlyScope::Class { module_superclass },
                    operand,
                    body,
                    param_defaults: Vec::new(),
                    locals: Vec::new(),
                },
                span,
            });
        }
        if let Some(module) = node.as_module_node() {
            let name =
                constant_path::qualified_name(&module.constant_path()).unwrap_or_default();
            let body = self.lower_refine_only_body(module.body().as_ref());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Scope {
                    scope: RefineOnlyScope::Module { name },
                    operand: None,
                    body,
                    param_defaults: Vec::new(),
                    locals: Vec::new(),
                },
                span,
            });
        }
        if let Some(sclass) = node.as_singleton_class_node() {
            let expr = sclass.expression();
            let of_self = expr.as_self_node().is_some();
            let operand = Some(self.lower_refine_only_node(&expr));
            let body = self.lower_refine_only_body(sclass.body().as_ref());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Scope {
                    scope: RefineOnlyScope::SingletonClass { of_self },
                    operand,
                    body,
                    param_defaults: Vec::new(),
                    locals: Vec::new(),
                },
                span,
            });
        }
        if let Some(lambda) = node.as_lambda_node() {
            let mut param_defaults = Vec::new();
            if let Some(params) = lambda.parameters() {
                if let Some(bp) = params.as_block_parameters_node() {
                    if let Some(p) = bp.parameters() {
                        for opt in p.optionals().iter() {
                            if let Some(o) = opt.as_optional_parameter_node() {
                                param_defaults.push(self.lower_refine_only_node(&o.value()));
                            }
                        }
                        for kw in p.keywords().iter() {
                            if let Some(o) = kw.as_optional_keyword_parameter_node() {
                                param_defaults.push(self.lower_refine_only_node(&o.value()));
                            }
                        }
                    }
                }
            }
            let body = self.lower_refine_only_body(lambda.body().as_ref());
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Scope {
                    scope: RefineOnlyScope::Lambda,
                    operand: None,
                    body,
                    param_defaults,
                    locals: constant_list_names(&lambda.locals()),
                },
                span,
            });
        }
        // Any other node: preserve its refine-relevant descendants. A leaf
        // still yields an `Other` placeholder so argument positions/arity
        // survive.
        let kids = direct_children(node);
        if kids.is_empty() {
            return self.push(Node::RefineOnly {
                kind: RefineOnlyKind::Other,
                span,
            });
        }
        let body: Vec<NodeId> = kids
            .iter()
            .map(|k| self.lower_refine_only_node(k))
            .collect();
        self.push(Node::RefineOnly {
            kind: RefineOnlyKind::Children { body },
            span,
        })
    }
}
