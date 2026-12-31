//! ADR-135 S3, the receiver-call and frame-access part (upstream #3653,
//! issues #3541 and #3578) — the port of `Inference::UnmodelledUse`.
//!
//! A local that holds a content fact and is used by code the engine did not
//! model takes the mutable-value floor (`Typer::mutable_value_floor`):
//!
//! - **a receiver call nothing models** (`receiver_floor`): the receiver is a
//!   local, the call is written plainly, through a literal `send` /
//!   `public_send` / `__send__`, or as an attribute write (`a.zz += 1`), and the
//!   selector is one its core class does not answer, one the project defines
//!   where a call on the core class finds it, or a per-object definer
//!   (`extend`, `define_singleton_method`, `singleton_class`, `def a.m`,
//!   `class << a`);
//! - **frame access** (`frame_floor`): a string `eval` (`eval`,
//!   `instance_eval` / `class_eval` / `module_eval` given arguments), a
//!   `local_variable_get` / `local_variable_set` whose name is computed, or a
//!   `Binding` handed to other code as a receiver or an argument.
//!
//! Only a binding that holds a literal shape or an empty-witness refinement
//! floors (`Typer::literal_shape`). The floor is applied twice: `unmodelled_floor`
//! runs with the other post-call effects of a call the evaluator runs, and
//! `unmodelled_after_statement` sweeps every call the statement holds where no
//! post-call effect runs (operands and closure bodies).

use std::collections::HashSet;
use std::rc::Rc;

use rigor_parse::object_effects_tables::{KEEPERS, OBJECT_KEEPERS};
use rigor_parse::{HandOff, HandOffArg, HandOffKind, LoweredAst, Node, NodeId};
use rigor_types::{Interner, Scalar, Type, TypeId};

use crate::{frozen_local, Scope, TypeEnv};

const STRING_EVALS: &[&str] = &["instance_eval", "class_eval", "module_eval"];
const FRAME_NAME_CALLS: &[&str] = &["local_variable_get", "local_variable_set"];
const BINDING_READERS: &[&str] = &[
    "local_variable_get",
    "local_variable_set",
    "local_variable_defined?",
    "local_variables",
    "receiver",
    "source_location",
];
const PER_OBJECT_DEFINERS: &[&str] = &["extend", "define_singleton_method", "singleton_class"];
const PROBES: &[&str] = &["dump_type", "assert_type"];
const VALUE_CLASSES: &[&str] = &[
    "Array", "Hash", "String", "Set", "Symbol", "Integer", "Float", "Rational", "Complex", "Range",
    "NilClass", "TrueClass", "FalseClass", "Regexp",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Answered,
    Unanswered,
    Defined,
}

impl<'i> crate::Typer<'i> {
    /// `UnmodelledUse.floor`: the scope after `call_id`, with the receiver
    /// local and every local of the frame floored where the call is an
    /// unmodelled use of them.
    pub(crate) fn unmodelled_floor(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        call_id: NodeId,
        scope: &Scope,
        before: &Scope,
    ) -> Scope {
        let Node::Call {
            receiver, method, ..
        } = ast.get(call_id)
        else {
            return scope.clone();
        };
        let empty = HashSet::new();
        let scope = self.argument_floor(
            ast,
            interner,
            call_id,
            scope,
            0,
            before,
            call_id,
            &empty,
            None,
        );
        let selector = self.sent_selector(ast, call_id, method);
        let scope = self.opaque_receiver_floor(
            ast,
            interner,
            call_id,
            scope,
            0,
            &empty,
            None,
        );
        let after_receiver = self.receiver_floor(
            ast,
            interner,
            *receiver,
            &selector,
            &scope,
            0,
            &empty,
            None,
        );
        self.frame_floor(ast, interner, call_id, &after_receiver)
    }

    /// `UnmodelledUse.after_statement`: the scope after the statement
    /// `node_id`, with each local floored that a call anywhere in it uses
    /// unmodelled. Skipped when no local holds a literal shape.
    pub(crate) fn unmodelled_after_statement(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node_id: NodeId,
        scope: &Scope,
        before: &Scope,
    ) -> Scope {
        if !self.content_local(interner, scope) {
            return scope.clone();
        }
        let empty = HashSet::new();
        self.sweep(
            ast,
            interner,
            node_id,
            scope.clone(),
            0,
            true,
            &empty,
            None,
            before,
            node_id,
        )
    }

    /// Apply the after-statement floor to the flat check env (the legacy
    /// replay's top-level/arm env) after one statement. The check readers
    /// splice the evaluator's Scope only for selected constructs, so the flat
    /// env itself carries the floor for later statements.
    pub(crate) fn check_floor_env(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node_id: NodeId,
        env: &mut TypeEnv,
        dead: &crate::dead::DeadPositions,
        before: Option<&Scope>,
    ) {
        let mut scope = Scope::new(interner);
        for (name, &ty) in env.iter() {
            if name.starts_with('@') || name.starts_with('$') {
                continue;
            }
            scope = scope.with_local(name, ty);
        }
        if !self.content_local(interner, &scope) {
            return;
        }
        if let Some(frame) = self.proof_program_frame(ast) {
            scope = scope.with_match_frame(frame);
        }
        let empty;
        let before = match before {
            Some(before) => before,
            None => {
                empty = Scope::new(interner);
                &empty
            }
        };
        self.check_floor_nested(ast, interner, node_id, &mut scope, dead, before);
        for (name, ty) in scope.local_entries() {
            if env.get(name.as_str()).copied() != Some(ty) {
                env.insert(Rc::from(name.as_str()), ty);
            }
        }
    }

    /// The file's top-level `MatchFrame`, memoized per AST — the flat check
    /// env's floor scope carries it so `FrozenLocal.proof` sees the frame
    /// body (the reference's file frame).
    fn proof_program_frame(&self, ast: &LoweredAst) -> Option<Rc<crate::match_rebinding::MatchFrame>> {
        let key = ast.uid() as usize;
        if let Some((cached_key, frame)) = self.proof_frame.borrow().as_ref() {
            if *cached_key == key {
                return Some(frame.clone());
            }
        }
        let Node::Program { body, .. } = ast.get(ast.root()) else {
            return None;
        };
        let frame = crate::match_rebinding::MatchFrame::new(body.clone());
        *self.proof_frame.borrow_mut() = Some((key, frame.clone()));
        Some(frame)
    }

    /// The statement-entry scope for the flat check env's after-statement
    /// floor, built only when some local holds a literal shape (the floor's
    /// own gate), so the common statement pays no clone.
    pub(crate) fn check_floor_before_scope(
        &self,
        interner: &mut Interner,
        env: &TypeEnv,
    ) -> Option<Scope> {
        if !env.iter().any(|(name, &ty)| {
            !name.starts_with('@')
                && !name.starts_with('$')
                && self.literal_shape(interner, ty)
        }) {
            return None;
        }
        let mut scope = Scope::new(interner);
        for (name, &ty) in env.iter() {
            if name.starts_with('@') || name.starts_with('$') {
                continue;
            }
            scope = scope.with_local(name, ty);
        }
        Some(scope)
    }

    /// The flat check env's after-statement floor for one statement and the
    /// nested statements the evaluator runs in its place (`if`/`case` arms, a
    /// `begin`'s body/clauses). A folded-dead arm is skipped; a loop body is
    /// not descended (the reference's loop exit does not carry its floor).
    fn check_floor_nested(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node_id: NodeId,
        scope: &mut Scope,
        dead: &crate::dead::DeadPositions,
        before: &Scope,
    ) {
        if dead.covers(ast.get(node_id).span()) {
            return;
        }
        *scope = self.unmodelled_after_statement(ast, interner, node_id, scope, before);
        let mut nested = |stmt: NodeId, scope: &mut Scope| {
            let entered = scope.clone();
            self.check_floor_nested(ast, interner, stmt, scope, dead, &entered);
        };
        match ast.get(node_id) {
            Node::If {
                then_body,
                else_body,
                ..
            } => {
                for &stmt in then_body.iter().chain(else_body.iter()) {
                    nested(stmt, scope);
                }
            }
            Node::Case {
                branches, else_body, ..
            } => {
                for &branch in branches {
                    match ast.get(branch) {
                        Node::When { body, .. } => {
                            for &stmt in body {
                                nested(stmt, scope);
                            }
                        }
                        Node::BeginRescue { body, .. } => {
                            for &stmt in body {
                                nested(stmt, scope);
                            }
                        }
                        _ => {}
                    }
                }
                for &stmt in else_body {
                    nested(stmt, scope);
                }
            }
            Node::When { body, .. } => {
                for &stmt in body {
                    nested(stmt, scope);
                }
            }
            Node::BeginRescue { body, .. } if !ast.is_paren_carrier(node_id) => {
                for &stmt in body {
                    nested(stmt, scope);
                }
            }
            _ => {}
        }
    }

    /// `UnmodelledUse.content_local?`: whether any local of the frame holds a
    /// literal shape.
    fn content_local(&self, interner: &Interner, scope: &Scope) -> bool {
        scope
            .local_entries()
            .iter()
            .any(|(_, ty)| self.literal_shape(interner, *ty))
    }

    /// `UnmodelledUse.sweep`: DFS over the statement. `nesting` counts the
    /// blocks and lambdas crossed; `flowing` is true while `node` is the
    /// statement itself or a branch, loop or begin the evaluator runs in its
    /// place (whose statement lists are skipped); a `def` body is not entered.
    #[allow(clippy::too_many_arguments)]
    fn sweep(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node_id: NodeId,
        scope: Scope,
        nesting: usize,
        flowing: bool,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
        before: &Scope,
        statement: NodeId,
    ) -> Scope {
        let mut scope = scope;
        let node = ast.get(node_id);
        match node {
            Node::Call {
                receiver,
                method,
                args,
                block_body,
                block_span,
                block_locals,
                block_params,
                block_param_defaults,
                ..
            } => {
                scope = self.argument_floor(
                    ast,
                    interner,
                    node_id,
                    &scope,
                    nesting,
                    before,
                    statement,
                    shadowed,
                    class_entry,
                );
                let selector = self.sent_selector(ast, node_id, method);
                scope = self.opaque_receiver_floor(
                    ast,
                    interner,
                    node_id,
                    scope,
                    nesting,
                    shadowed,
                    class_entry,
                );
                scope = self.receiver_floor(
                    ast,
                    interner,
                    *receiver,
                    &selector,
                    &scope,
                    nesting,
                    shadowed,
                    class_entry,
                );
                scope = self.frame_floor(ast, interner, node_id, &scope);
                // CallNode children: receiver, arguments, block. The call is
                // not a flow node, so `flowing` is false below it.
                if let Some(recv) = receiver {
                    scope = self.sweep(
                        ast,
                        interner,
                        *recv,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        class_entry, before, statement, );
                }
                for &arg in args {
                    scope = self.sweep(
                        ast,
                        interner,
                        arg,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        class_entry, before, statement, );
                }
                if block_span.is_some() {
                    let mut inner_shadowed = shadowed.clone();
                    inner_shadowed.extend(block_locals.iter().cloned());
                    inner_shadowed.extend(block_params.iter().map(|(name, _)| name.clone()));
                    for &default in block_param_defaults {
                        scope = self.sweep(
                            ast,
                            interner,
                            default,
                            scope,
                            nesting + 1,
                            false,
                            &inner_shadowed,
                            class_entry, before, statement, );
                    }
                    for &stmt in block_body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting + 1,
                            false,
                            &inner_shadowed,
                            class_entry, before, statement, );
                    }
                } else {
                    // A `&expr` block-pass is an operand, not a closure body.
                    for &stmt in block_body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                }
                scope
            }
            Node::AttrWrite {
                receiver, value, ..
            } => {
                if let Node::AttrWrite {
                    receiver: Some(recv),
                    read_name,
                    write_name,
                    ..
                } = node
                {
                    scope = self.receiver_floor(
                        ast,
                        interner,
                        Some(*recv),
                        read_name,
                        &scope,
                        nesting,
                        shadowed,
                        class_entry,
                    );
                    scope = self.receiver_floor(
                        ast,
                        interner,
                        Some(*recv),
                        write_name,
                        &scope,
                        nesting,
                        shadowed,
                        class_entry,
                    );
                }
                if let Some(recv) = receiver {
                    scope = self.sweep(
                        ast,
                        interner,
                        *recv,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        class_entry, before, statement, );
                }
                scope = self.sweep(
                    ast,
                    interner,
                    *value,
                    scope,
                    nesting,
                    false,
                    shadowed,
                    class_entry, before, statement, );
                scope
            }
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                fn floor_targets(
                    typer: &crate::Typer<'_>,
                    interner: &mut Interner,
                    targets: &rigor_parse::MultiTargets,
                    scope: Scope,
                    nesting: usize,
                    shadowed: &HashSet<String>,
                    class_entry: Option<usize>,
                ) -> Scope {
                    let mut scope = scope;
                    for target in targets
                        .lefts
                        .iter()
                        .chain(targets.rest.as_deref())
                        .chain(targets.rights.iter())
                    {
                        scope = match target {
                            rigor_parse::MultiTarget::CallTarget {
                                receiver: Some((name, depth)),
                                method,
                                ..
                            } => {
                                if (*depth as usize) < nesting
                                    || shadowed.contains(name.as_str())
                                    || class_entry.is_some_and(|e| e > 0)
                                {
                                    scope
                                } else {
                                    let Some(ty) = scope.local(name) else {
                                        continue;
                                    };
                                    if typer.literal_shape(interner, ty)
                                        && typer.unmodelled_receiver_call(
                                            interner, ty, method, &scope,
                                        )
                                    {
                                        typer.floor_local(interner, &scope, name, ty)
                                    } else {
                                        scope
                                    }
                                }
                            }
                            rigor_parse::MultiTarget::Nested(inner) => floor_targets(
                                typer, interner, inner, scope, nesting, shadowed, class_entry,
                            ),
                            _ => scope,
                        };
                    }
                    scope
                }
                scope = floor_targets(
                    self,
                    interner,
                    targets,
                    scope,
                    nesting,
                    shadowed,
                    class_entry,
                );
                scope = self.sweep(
                    ast,
                    interner,
                    *value,
                    scope,
                    nesting,
                    false,
                    shadowed,
                    class_entry, before, statement, );
                for &expr in target_exprs {
                    scope = self.sweep(
                        ast,
                        interner,
                        expr,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        class_entry, before, statement, );
                }
                scope
            }
            // `def a.m` and `class << a` open a frame of their own and are not
            // entered: only the target local is floored.
            Node::Definition {
                receiver_expr,
                singleton_operand,
                is_singleton_class,
                ..
            } => {
                let target = if *is_singleton_class {
                    *singleton_operand
                } else {
                    *receiver_expr
                };
                if let Some(target) = target {
                    self.floor_read(
                        ast,
                        interner,
                        target,
                        &scope,
                        nesting,
                        shadowed,
                        class_entry,
                    )
                } else {
                    scope
                }
            }
            Node::Lambda {
                body,
                param_defaults,
                locals,
                ..
            } => {
                let mut inner_shadowed = shadowed.clone();
                inner_shadowed.extend(locals.iter().cloned());
                for &default in param_defaults {
                    scope = self.sweep(
                        ast,
                        interner,
                        default,
                        scope,
                        nesting + 1,
                        false,
                        &inner_shadowed,
                        class_entry, before, statement, );
                }
                for &stmt in body {
                    scope = self.sweep(
                        ast,
                        interner,
                        stmt,
                        scope,
                        nesting + 1,
                        false,
                        &inner_shadowed,
                        class_entry, before, statement, );
                }
                scope
            }
            Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => {
                let entry = Some(nesting);
                for &stmt in body {
                    scope = self.sweep(
                        ast,
                        interner,
                        stmt,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        entry, before, statement, );
                }
                scope
            }
            Node::If {
                predicate,
                then_body,
                else_body,
                ..
            } => {
                scope = self.sweep(
                    ast,
                    interner,
                    *predicate,
                    scope,
                    nesting,
                    flowing,
                    shadowed,
                    class_entry, before, statement, );
                if !flowing {
                    for &stmt in then_body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                    for &stmt in else_body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                }
                scope
            }
            Node::Case {
                predicate,
                branches,
                else_body,
                ..
            } => {
                if let Some(predicate) = predicate {
                    scope = self.sweep(
                        ast,
                        interner,
                        *predicate,
                        scope,
                        nesting,
                        flowing,
                        shadowed,
                        class_entry, before, statement, );
                }
                for &branch in branches {
                    scope = self.sweep(
                        ast,
                        interner,
                        branch,
                        scope,
                        nesting,
                        flowing,
                        shadowed,
                        class_entry, before, statement, );
                }
                if !flowing {
                    for &stmt in else_body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                }
                scope
            }
            Node::When {
                conditions, body, ..
            } => {
                for &cond in conditions {
                    scope = self.sweep(
                        ast,
                        interner,
                        cond,
                        scope,
                        nesting,
                        flowing,
                        shadowed,
                        class_entry, before, statement, );
                }
                if !flowing {
                    for &stmt in body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                }
                scope
            }
            Node::Loop {
                predicate, body, ..
            } => {
                if let Some(predicate) = predicate {
                    scope = self.sweep(
                        ast,
                        interner,
                        *predicate,
                        scope,
                        nesting,
                        flowing,
                        shadowed,
                        class_entry, before, statement, );
                }
                if !flowing {
                    for &stmt in body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                }
                scope
            }
            Node::BeginRescue {
                body, clauses, ..
            } if !ast.is_paren_carrier(node_id) => {
                if flowing {
                    // The evaluator runs the body/rescue/else/ensure statement
                    // lists itself; only the rescue exception expressions are
                    // non-statement children.
                    for clause in clauses {
                        for &exc in &clause.exceptions {
                            scope = self.sweep(
                                ast,
                                interner,
                                exc,
                                scope,
                                nesting,
                                true,
                                shadowed,
                                class_entry, before, statement, );
                        }
                    }
                } else {
                    for &stmt in body {
                        scope = self.sweep(
                            ast,
                            interner,
                            stmt,
                            scope,
                            nesting,
                            false,
                            shadowed,
                            class_entry, before, statement, );
                    }
                }
                scope
            }
            Node::Statements {
                kind: rigor_parse::StatementsKind::Inert,
                span,
                body,
                ..
            } => {
                if self.statement_yields(ast).contains(span) {
                    scope = self.yielded_floor(ast, interner, *span, scope);
                }
                if ast.hand_off(node_id).is_some() {
                    scope = self.argument_floor(
                        ast,
                        interner,
                        node_id,
                        &scope,
                        nesting,
                        before,
                        statement,
                        shadowed,
                        class_entry,
                    );
                }
                for &stmt in body {
                    scope = self.sweep(
                        ast,
                        interner,
                        stmt,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        class_entry, before, statement, );
                }
                scope
            }
            other => {
                for child in crate::evaluator::children_of(other) {
                    scope = self.sweep(
                        ast,
                        interner,
                        child,
                        scope,
                        nesting,
                        false,
                        shadowed,
                        class_entry, before, statement, );
                }
                scope
            }
        }
    }

    /// `UnmodelledUse::argument_hand_off.argument_floor`: floor each local
    /// `node_id` hands bare and does not borrow.
    #[allow(clippy::too_many_arguments)]
    fn argument_floor(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node_id: NodeId,
        scope: &Scope,
        nesting: usize,
        before: &Scope,
        statement: NodeId,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> Scope {
        let Some(hand) = ast.hand_off(node_id) else {
            return scope.clone();
        };
        if !self.hands_content_local(ast, interner, hand, scope, shadowed, class_entry) {
            return scope.clone();
        }
        if !self.escaping_hand_off(
            ast,
            interner,
            node_id,
            hand.kind,
            scope,
            nesting,
            shadowed,
            class_entry,
        ) {
            return scope.clone();
        }
        let mut scope = scope.clone();
        let mut floor_one = |scope: Scope, arg: &HandOffArg| -> Scope {
            let Some(name) =
                self.local_read_name(ast, Some(arg.node), shadowed, class_entry)
            else {
                return scope;
            };
            let Some(ty) = scope.local(name) else {
                return scope;
            };
            let held = before.local(name);
            let allow_literal = nesting > 0
                || Self::writes_local(ast, statement, name)
                || self.read_ahead(ast, statement, name, hand);
            let Some(floored) = self.hand_off_floor(interner, ty, held, arg.copied, allow_literal)
            else {
                return scope;
            };
            self.floor_handed_local(ast, interner, &scope, name, ty, floored)
        };
        for arg in &hand.args {
            scope = floor_one(scope, arg);
        }
        if let Some(block_pass) = hand.block_pass {
            scope = floor_one(
                scope,
                &HandOffArg {
                    node: block_pass,
                    copied: false,
                },
            );
        }
        scope
    }

    /// `argument_hand_off.hands_content_local?`: whether an argument or the
    /// block-pass is a local of this frame that holds a content fact not
    /// already at its floor.
    fn hands_content_local(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        hand: &HandOff,
        scope: &Scope,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> bool {
        if let Some(block_pass) = hand.block_pass {
            if self.content_read(ast, interner, block_pass, scope, shadowed, class_entry) {
                return true;
            }
        }
        hand.args.iter().any(|arg| {
            self.content_read(ast, interner, arg.node, scope, shadowed, class_entry)
        })
    }

    fn content_read(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        node_id: NodeId,
        scope: &Scope,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> bool {
        let Some(name) = self.local_read_name(ast, Some(node_id), shadowed, class_entry) else {
            return false;
        };
        let Some(ty) = scope.local(name) else {
            return false;
        };
        self.literal_shape(interner, ty) && !self.floored_shape(interner, ty)
    }

    /// `argument_hand_off.floored_shape?`: a closed non-empty `HashShape`
    /// whose values are all `Dynamic[top]`.
    fn floored_shape(&self, interner: &Interner, ty: TypeId) -> bool {
        let Type::HashShape(members, false) = interner.get(ty) else {
            return false;
        };
        !members.is_empty()
            && members
                .iter()
                .all(|m| self.is_gradual_top(interner, m.value))
    }

    fn is_gradual_top(&self, interner: &Interner, ty: TypeId) -> bool {
        matches!(interner.get(ty), Type::Dynamic(facet) if *facet == interner.top())
    }

    /// `argument_hand_off.escaping_hand_off?`: whether `node_id` hands its
    /// arguments to code nothing models.
    #[allow(clippy::too_many_arguments)]
    fn escaping_hand_off(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node_id: NodeId,
        kind: HandOffKind,
        scope: &Scope,
        nesting: usize,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> bool {
        if kind != HandOffKind::Call {
            return true;
        }
        let Node::Call {
            receiver, method, ..
        } = ast.get(node_id)
        else {
            return true;
        };
        if self.probe(ast, *receiver, method) {
            return false;
        }
        let receiver = *receiver;
        if nesting > 0 && receiver.is_some_and(|r| Self::reads_local(ast, r)) {
            return true;
        }
        if self.hand_off_census_owned(ast, node_id) {
            return false;
        }
        let Some(r) = receiver else {
            return true;
        };
        if matches!(ast.get(r), Node::SelfExpr { .. }) {
            return true;
        }
        let selector = self.sent_selector(ast, node_id, method);
        let recv_ty = crate::narrowing::type_of_in_scope(ast, self, r, scope, interner);
        let _ = (shadowed, class_entry);
        !self.core_reader(interner, recv_ty, &selector, scope)
    }

    fn probe(&self, ast: &LoweredAst, receiver: Option<NodeId>, method: &str) -> bool {
        if !PROBES.contains(&method) {
            return false;
        }
        match receiver {
            None => true,
            Some(r) => matches!(ast.get(r), Node::ConstantRead { .. }),
        }
    }

    /// `StatementEvaluator#hand_off_census_owned?` as a name-based
    /// over-approximation: a call that resolves to a project body, a literal
    /// send naming one, or an opaque sink is owned by the callee floor, so
    /// `argument_floor` leaves it alone.
    fn hand_off_census_owned(&self, ast: &LoweredAst, node_id: NodeId) -> bool {
        let Node::Call {
            receiver,
            method,
            ..
        } = ast.get(node_id)
        else {
            return false;
        };
        if matches!(method.as_str(), "send" | "public_send" | "__send__") {
            return match self.reflective_called_name(ast, node_id) {
                Some(target) => {
                    self.source.call_may_mutate_arguments(&target)
                        || self.source.project_method_name_any(&target)
                }
                None => true,
            };
        }
        match method.as_str() {
            "call" if receiver.is_some() => return true,
            "instance_exec" | "class_exec" | "module_exec" => return true,
            _ => {}
        }
        self.source.call_may_mutate_arguments(method)
            || self.source.project_method_name_any(method)
    }

    /// `argument_hand_off.core_reader?`: whether `selector` on a receiver of
    /// `ty` is a method of a value class that Ruby's own signatures declare,
    /// that the project does not redefine and that does not keep its argument.
    fn core_reader(
        &self,
        interner: &Interner,
        ty: TypeId,
        selector: &str,
        scope: &Scope,
    ) -> bool {
        if let Type::Union(members) = interner.get(ty) {
            let members = members.clone();
            return members
                .iter()
                .all(|&m| self.core_reader(interner, m, selector, scope));
        }
        let Some(class_name) = self.value_class(interner, ty) else {
            return false;
        };
        if OBJECT_KEEPERS.contains(&selector) {
            return false;
        }
        if KEEPERS
            .iter()
            .find(|(class, _)| *class == class_name)
            .is_some_and(|(_, selectors)| selectors.contains(&selector))
        {
            return false;
        }
        if !self.index.class_has_method(class_name, selector) {
            return false;
        }
        if self
            .index
            .instance_method_declared_outside_core(class_name, selector)
        {
            return false;
        }
        !self.project_definer(interner, scope, class_name, selector)
    }

    /// `argument_hand_off.value_class`: the value class a content carrier is
    /// an instance of, or `None`.
    fn value_class<'a>(
        &'a self,
        interner: &'a Interner,
        ty: TypeId,
    ) -> Option<&'a str> {
        let name: &str = match interner.get(ty) {
            Type::Tuple(_) => "Array",
            Type::HashShape(_, _) => "Hash",
            Type::Constant(scalar) => match scalar {
                Scalar::Str(_) | Scalar::BrokenStr(_) => "String",
                Scalar::Int(_) | Scalar::BigInt(_) => "Integer",
                Scalar::Float(_) => "Float",
                Scalar::Sym(_) => "Symbol",
                Scalar::Bool(true) => "TrueClass",
                Scalar::Bool(false) => "FalseClass",
                Scalar::Nil => "NilClass",
                Scalar::Range(_) => "Range",
                Scalar::Regexp(_) => "Regexp",
                Scalar::Opaque(_) => return None,
            },
            Type::Nominal { class, .. } => self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class))?,
            Type::IntegerRange { .. } => "Integer",
            Type::FloatRange(_) => "Float",
            Type::Difference { base, .. } | Type::Refined { base, .. } => {
                return self.value_class(interner, *base);
            }
            _ => return None,
        };
        VALUE_CLASSES.contains(&name).then_some(name)
    }

    /// `argument_hand_off.literal_member?`: a tuple, a hash shape, or a
    /// literal constant (alone or in a union).
    fn literal_member(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Constant(_) => self.literal_shape(interner, ty),
            Type::Union(members) => {
                let members = members.clone();
                members.iter().any(|&m| self.literal_member(interner, m))
            }
            _ => false,
        }
    }

    /// `argument_hand_off.hand_off_floor`: the floor a hand-off gives a local
    /// of `ty`, or `None` when it changes nothing.
    fn hand_off_floor(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        held: Option<TypeId>,
        copied: bool,
        allow_literal: bool,
    ) -> Option<TypeId> {
        if !self.literal_shape(interner, ty) {
            return None;
        }
        if held != Some(ty) && (!self.literal_member(interner, ty) || !allow_literal) {
            return None;
        }
        let floored = if copied {
            self.splat_floor(interner, ty)
        } else {
            self.mutable_value_floor(interner, ty)
        };
        (floored != ty).then_some(floored)
    }

    /// `argument_hand_off.floor_handed_local`: a deeply frozen local keeps
    /// what the proof covers; a shallow-frozen container takes its slot
    /// floor; anything else takes `floored`.
    fn floor_handed_local(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        scope: &Scope,
        name: &str,
        ty: TypeId,
        floored: TypeId,
    ) -> Scope {
        let proof = frozen_local::proof(ast, scope, name);
        if proof == Some(frozen_local::DEEP) {
            return scope.clone();
        }
        let floored = if proof.is_some() {
            self.frozen_container_floor(interner, ty)
        } else {
            floored
        };
        if floored == ty {
            scope.clone()
        } else {
            scope.with_mutated_local(name, floored)
        }
    }

    /// `argument_hand_off.read_ahead?`: whether `statement` reads `name`
    /// before the hand-off returns, other than as its own argument.
    fn read_ahead(
        &self,
        ast: &LoweredAst,
        statement: NodeId,
        name: &str,
        hand: &HandOff,
    ) -> bool {
        let mut own: Vec<NodeId> = Vec::new();
        for arg in &hand.args {
            if matches!(ast.get(arg.node), Node::LocalVariableRead { name: n, .. } if n == name) {
                own.push(arg.node);
            }
        }
        if let Some(block_pass) = hand.block_pass {
            if matches!(ast.get(block_pass), Node::LocalVariableRead { name: n, .. } if n == name) {
                own.push(block_pass);
            }
        }
        read_before(ast, statement, name, hand.end_offset, &own)
    }

    /// `UnmodelledUse.receiver_floor`: the local `receiver` reads floored when
    /// nothing models a call of `selector` for the class the local holds.
    #[allow(clippy::too_many_arguments)]
    /// `OpaqueMutation.floor`: the receiver local of an opaque form
    /// (`o.send(name)`, `o.method(name).call`, `o.instance_eval` running
    /// code) takes `AliasMutationFloor.callee_floor` (the class kept:
    /// `[1]` -> `Array[Dynamic[top]]`), before `UnmodelledUse.receiver_floor`.
    #[allow(clippy::too_many_arguments)]
    fn opaque_receiver_floor(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        call_id: NodeId,
        scope: Scope,
        nesting: usize,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> Scope {
        let node = ast.get(call_id);
        let Node::Call { receiver: Some(receiver), .. } = node else {
            return scope;
        };
        let names = crate::flow_writes::opaque_receiver_locals(ast, node);
        if names.is_empty() {
            return scope;
        }
        let Some(name) = self.local_read_name(ast, Some(*receiver), shadowed, class_entry) else {
            return scope;
        };
        if !names.iter().any(|n| n == name) {
            return scope;
        }
        let _ = nesting;
        let Some(ty) = scope.local(name) else {
            return scope;
        };
        let Some(floored) = self.callee_floor(interner, ty) else {
            return scope;
        };
        scope.with_mutated_local(name, floored)
    }

    #[allow(clippy::too_many_arguments)]
    fn receiver_floor(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        receiver: Option<NodeId>,
        selector: &str,
        scope: &Scope,
        nesting: usize,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> Scope {
        let Some(name) = self.local_read_name(ast, receiver, shadowed, class_entry) else {
            return scope.clone();
        };
        let Some(ty) = scope.local(name) else {
            return scope.clone();
        };
        if !self.literal_shape(interner, ty) {
            return scope.clone();
        }
        if !self.unmodelled_receiver_call(interner, ty, selector, scope) {
            return scope.clone();
        }
        let _ = nesting;
        self.floor_local(interner, scope, name, ty)
    }

    /// Whether `receiver` is a local read that resolves to the statement's
    /// frame (not a block/lambda shadow, and not a class/module body's own
    /// scope entered from inside a closure).
    fn local_read_name<'a>(
        &self,
        ast: &'a LoweredAst,
        receiver: Option<NodeId>,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> Option<&'a str> {
        let Node::LocalVariableRead { name, .. } = ast.get(receiver?) else {
            return None;
        };
        if shadowed.contains(name.as_str()) {
            return None;
        }
        if class_entry.is_some_and(|entry_nesting| entry_nesting > 0) {
            return None;
        }
        Some(name.as_str())
    }

    /// `Source::ReflectiveCall.called_name` for the literal `send` family:
    /// the literal name a `send` / `public_send` / `__send__` is given
    /// (recursing through nested send spellings), ignoring any block.
    fn reflective_called_name(&self, ast: &LoweredAst, call_id: NodeId) -> Option<String> {
        let Node::Call { method, args, .. } = ast.get(call_id) else {
            return None;
        };
        if !matches!(method.as_str(), "send" | "public_send" | "__send__") || args.is_empty() {
            return None;
        }
        let mut index = 0usize;
        loop {
            let name = self.literal_name(ast, args[index])?;
            if matches!(name.as_str(), "send" | "public_send" | "__send__")
                && args.len() > index + 1
            {
                index += 1;
                continue;
            }
            return Some(name);
        }
    }

    /// `UnmodelledUse.sent_selector`: the literal name a `send` /
    /// `public_send` / `__send__` is given, else the call's own name.
    fn sent_selector(&self, ast: &LoweredAst, call_id: NodeId, method: &str) -> String {
        self.reflective_called_name(ast, call_id)
            .unwrap_or_else(|| method.to_string())
    }

    /// `UnmodelledUse.unmodelled_receiver_call?`: whether a call of `selector`
    /// on a value of `ty` is one nothing models.
    fn unmodelled_receiver_call(
        &self,
        interner: &Interner,
        ty: TypeId,
        selector: &str,
        scope: &Scope,
    ) -> bool {
        if PER_OBJECT_DEFINERS.contains(&selector) {
            return true;
        }
        let Type::Union(members) = interner.get(ty) else {
            return self.member_verdict(interner, ty, selector, scope)
                != Some(Verdict::Answered);
        };
        let members = members.clone();
        let mut answered = false;
        let mut unanswered = false;
        for member in members {
            match self.member_verdict(interner, member, selector, scope) {
                Some(Verdict::Defined) => return true,
                Some(Verdict::Answered) => answered = true,
                Some(Verdict::Unanswered) => unanswered = true,
                None => {}
            }
        }
        unanswered && !answered
    }

    /// `UnmodelledUse.member_verdict`: what the core class of one carrier says
    /// of `selector`.
    fn member_verdict(
        &self,
        interner: &Interner,
        ty: TypeId,
        selector: &str,
        scope: &Scope,
    ) -> Option<Verdict> {
        let class_name = self.unmodelled_carrier_class(interner, ty)?;
        if !self.index.class_has_method(class_name, selector) {
            return Some(if self.project_definer(interner, scope, class_name, selector) {
                Verdict::Defined
            } else {
                Verdict::Unanswered
            });
        }
        if self
            .index
            .instance_method_declared_outside_core(class_name, selector)
        {
            return Some(Verdict::Defined);
        }
        Some(if self.project_definer(interner, scope, class_name, selector) {
            Verdict::Defined
        } else {
            Verdict::Answered
        })
    }

    /// `UnmodelledUse.project_definer?`: whether the project defines
    /// `selector` where a call on an instance of the core class `class_name`
    /// finds it.
    fn project_definer(
        &self,
        interner: &Interner,
        scope: &Scope,
        class_name: &str,
        selector: &str,
    ) -> bool {
        let _ = (interner, scope);
        if !self
            .source
            .refining_modules(self.index, class_name, selector, false)
            .is_empty()
        {
            return true;
        }
        if !self.source.project_method_name_any(selector) {
            return false;
        }
        if self
            .source
            .project_instance_definer_exists(class_name, selector)
        {
            return true;
        }
        for owner in self.index.instance_ancestor_names(class_name) {
            if self
                .source
                .project_defines_instance_method_on(owner, selector)
            {
                return true;
            }
        }
        false
    }

    /// `UnmodelledUse.carrier_class`: the core class a content carrier is an
    /// instance of, or None for a type that carries no content fact.
    fn unmodelled_carrier_class(&self, interner: &Interner, ty: TypeId) -> Option<&'static str> {
        match interner.get(ty) {
            Type::Tuple(_) => Some("Array"),
            Type::HashShape(_, _) => Some("Hash"),
            Type::Constant(rigor_types::Scalar::Str(_) | rigor_types::Scalar::BrokenStr(_)) => {
                Some("String")
            }
            Type::Nominal { class, .. } => match self.index.class_name_for_id(*class) {
                Some(class @ ("Array" | "Hash" | "String")) => Some(class),
                _ => None,
            },
            Type::Refined { base, .. } | Type::Difference { base, .. } => {
                self.unmodelled_carrier_class(interner, *base)
            }
            Type::Intersection(members) => members
                .iter()
                .find_map(|&m| self.unmodelled_carrier_class(interner, m)),
            _ => None,
        }
    }

    /// `UnmodelledUse.frame_floor`: every local floored when `call_id` reaches
    /// the frame's locals without naming one, or only the named local for a
    /// literal-name `local_variable_set`.
    fn frame_floor(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        call_id: NodeId,
        scope: &Scope,
    ) -> Scope {
        if let Some(name) = self.written_local(ast, call_id) {
            return self.floor_named(interner, scope, &name);
        }
        if !self.frame_access(ast, interner, call_id, scope) {
            return scope.clone();
        }
        let mut acc = scope.clone();
        for (name, ty) in scope.local_entries() {
            if self.literal_shape(interner, ty) {
                acc = self.floor_local(interner, &acc, &name, ty);
            }
        }
        acc
    }

    /// `UnmodelledUse.written_local`: the local a `local_variable_set` with a
    /// literal name rebinds.
    fn written_local(&self, ast: &LoweredAst, call_id: NodeId) -> Option<String> {
        let Node::Call { method, args, .. } = ast.get(call_id) else {
            return None;
        };
        if method != "local_variable_set" {
            return None;
        }
        args.first().and_then(|&arg| self.literal_name(ast, arg))
    }

    fn floor_named(&self, interner: &mut Interner, scope: &Scope, name: &str) -> Scope {
        let Some(ty) = scope.local(name) else {
            return scope.clone();
        };
        if !self.literal_shape(interner, ty) {
            return scope.clone();
        }
        self.floor_local(interner, scope, name, ty)
    }

    /// `UnmodelledUse.frame_access?`: a string `eval`, a computed
    /// `local_variable_get` / `local_variable_set`, or a `Binding` handed on.
    fn frame_access(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        call_id: NodeId,
        scope: &Scope,
    ) -> bool {
        let Node::Call {
            receiver,
            method,
            args,
            ..
        } = ast.get(call_id)
        else {
            return false;
        };
        if self.frame_call(ast, method, args)
            || self.sent_frame_call(ast, call_id, method, args)
        {
            return true;
        }
        if !BINDING_READERS.contains(&method.as_str())
            && self.binding_value(ast, interner, *receiver, scope)
        {
            return true;
        }
        self.binding_argument(ast, interner, args, scope)
    }

    /// `UnmodelledUse.frame_call?`: a call that runs a string against the
    /// frame, or reads/writes a local whose name is computed.
    fn frame_call(&self, ast: &LoweredAst, method: &str, args: &[NodeId]) -> bool {
        if method == "eval" {
            return true;
        }
        if args.is_empty() {
            return false;
        }
        STRING_EVALS.contains(&method)
            || (FRAME_NAME_CALLS.contains(&method) && self.literal_name(ast, args[0]).is_none())
    }

    /// `UnmodelledUse.sent_frame_call?`: a frame call reached through a
    /// reflective spelling with a literal name.
    fn sent_frame_call(
        &self,
        ast: &LoweredAst,
        call_id: NodeId,
        method: &str,
        args: &[NodeId],
    ) -> bool {
        let Some(sent) = self.reflective_called_name(ast, call_id) else {
            return false;
        };
        if sent == method {
            return false;
        }
        sent == "eval"
            || FRAME_NAME_CALLS.contains(&sent.as_str())
            || (STRING_EVALS.contains(&sent.as_str()) && args.len() > 1)
    }

    /// `UnmodelledUse.binding_argument?`: a `Binding` handed as a positional
    /// or keyword argument.
    fn binding_argument(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        args: &[NodeId],
        scope: &Scope,
    ) -> bool {
        args.iter().any(|&arg| match ast.get(arg) {
            Node::HashLit {
                keyword: true,
                keyword_values,
                ..
            } => keyword_values
                .iter()
                .any(|&value| self.binding_value(ast, interner, Some(value), scope)),
            _ => self.binding_value(ast, interner, Some(arg), scope),
        })
    }

    /// `UnmodelledUse.binding_value?`: the frame's `Binding`, or a local bound
    /// to one.
    fn binding_value(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        node: Option<NodeId>,
        scope: &Scope,
    ) -> bool {
        let Some(node) = node else {
            return false;
        };
        match ast.get(node) {
            Node::Call { method, args, .. } => method == "binding" && args.is_empty(),
            Node::LocalVariableRead { name, .. } => {
                let Some(ty) = scope.local(name) else {
                    return false;
                };
                let Type::Nominal { class, .. } = interner.get(ty) else {
                    return false;
                };
                self.index.class_name_for_id(*class) == Some("Binding")
            }
            _ => false,
        }
    }

    fn literal_name(&self, ast: &LoweredAst, node_id: NodeId) -> Option<String> {
        match ast.get(node_id) {
            Node::SymbolLit { value, .. } => Some(value.clone()),
            Node::StringLit {
                value,
                broken: None,
                ..
            } => Some(value.clone()),
            _ => None,
        }
    }

    /// `UnmodelledUse.floor_read`: the local `node` reads floored.
    #[allow(clippy::too_many_arguments)]
    fn floor_read(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        node: NodeId,
        scope: &Scope,
        _nesting: usize,
        shadowed: &HashSet<String>,
        class_entry: Option<usize>,
    ) -> Scope {
        let Some(name) = self.local_read_name(ast, Some(node), shadowed, class_entry) else {
            return scope.clone();
        };
        self.floor_named(interner, scope, name)
    }

    /// `argument_hand_off.writes_local?`: whether `statement` writes `name`
    /// anywhere in it, a closure's body included.
    fn writes_local(ast: &LoweredAst, node_id: NodeId, name: &str) -> bool {
        let hit = match ast.get(node_id) {
            Node::LocalVariableWrite { name: written, .. }
            | Node::LocalVariableOpWrite { name: written, .. } => written == name,
            Node::MultiWrite { targets, .. } => targets
                .bound_names()
                .iter()
                .any(|(bound, _)| bound == name),
            Node::Loop {
                index, index_target, ..
            } => {
                let target_binds = index_target.as_ref().is_some_and(|t| {
                    let mut names = Vec::new();
                    t.collect_bound_names(&mut names);
                    names.iter().any(|(b, _)| b == name)
                });
                index.iter().any(|(n, _)| n == name) || target_binds
            }
            Node::BeginRescue { clauses, .. } => clauses
                .iter()
                .any(|clause| clause.bound_name.as_deref() == Some(name)),
            Node::UnmodeledWrite { names, .. } => names.iter().any(|n| n == name),
            _ => false,
        };
        if hit {
            return true;
        }
        frozen_local::child_nodes(ast, node_id)
            .into_iter()
            .any(|child| Self::writes_local(ast, child, name))
    }

    /// `argument_hand_off.reads_local?`: `it` and `_1` lower as local reads.
    fn reads_local(ast: &LoweredAst, node_id: NodeId) -> bool {
        if matches!(ast.get(node_id), Node::LocalVariableRead { .. }) {
            return true;
        }
        frozen_local::child_nodes(ast, node_id)
            .into_iter()
            .any(|child| Self::reads_local(ast, child))
    }

    /// Memoized `flow_writes::statement_yield_spans` for this AST.
    fn statement_yields(
        &self,
        ast: &LoweredAst,
    ) -> Rc<HashSet<rigor_parse::Span>> {
        let key = ast.uid() as usize;
        if let Some((cached_key, set)) = self.statement_yields.borrow().as_ref() {
            if *cached_key == key {
                return set.clone();
            }
        }
        let set = Rc::new(crate::flow_writes::statement_yield_spans(ast));
        *self.statement_yields.borrow_mut() = Some((key, set.clone()));
        set
    }

    /// `OpaqueMutation.yielded`: floor each local a statement `yield` hands
    /// bare with `AliasMutationFloor.callee_floor` (the class kept, no
    /// gradual top wrapper), before `argument_floor` sees the hand-off.
    fn yielded_floor(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        span: rigor_parse::Span,
        scope: Scope,
    ) -> Scope {
        let Some((_, locals)) = ast.yield_spans().iter().find(|(s, _)| *s == span) else {
            return scope;
        };
        let mut scope = scope;
        for name in locals {
            let Some(ty) = scope.local(name) else {
                continue;
            };
            let Some(floored) = self.callee_floor(interner, ty) else {
                continue;
            };
            scope = scope.with_mutated_local(name, floored);
        }
        scope
    }

    /// `UnmodelledUse.floor_local`: rebind the local to its mutable-value
    /// floor through `Scope::with_mutated_local`.
    fn floor_local(
        &self,
        interner: &mut Interner,
        scope: &Scope,
        name: &str,
        ty: TypeId,
    ) -> Scope {
        let floored = self.mutable_value_floor(interner, ty);
        if floored == ty {
            scope.clone()
        } else {
            scope.with_mutated_local(name, floored)
        }
    }
}

/// `argument_hand_off.read_before?`: whether `node` reads `name` before
/// `limit`, other than as one of the hand-off's own argument reads.
fn read_before(
    ast: &LoweredAst,
    node_id: NodeId,
    name: &str,
    limit: usize,
    own: &[NodeId],
) -> bool {
    if ast.get(node_id).span().0 >= limit {
        return false;
    }
    if matches!(ast.get(node_id), Node::LocalVariableRead { name: n, .. } if n == name) {
        return !own.contains(&node_id);
    }
    frozen_local::child_nodes(ast, node_id)
        .into_iter()
        .any(|child| read_before(ast, child, name, limit, own))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};
    use rigor_types::{Algebra, Scalar, ShapeKey, ShapeMember};

    use crate::{SourceIndex, Typer};

    fn eval_exit(src: &str) -> (Interner, CoreIndex, LoweredAst, Scope) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let typer = Typer::with_source(&index, &source);
        let mut interner = Interner::new();
        let evaluation = crate::evaluator::evaluate_program(&ast, &typer, &mut interner);
        (interner, index, ast, evaluation.exit)
    }

    fn local_type(src: &str, name: &str) -> (Interner, CoreIndex, TypeId) {
        let (interner, index, _ast, scope) = eval_exit(src);
        let ty = scope.local(name).unwrap_or_else(|| panic!("{name} unbound in {src}"));
        (interner, index, ty)
    }

    fn assert_dynamic(src: &str, name: &str) {
        let (i, _idx, ty) = local_type(src, name);
        assert!(
            matches!(i.get(ty), Type::Dynamic(_)),
            "expected {name} floored in {src}, got {}",
            rigor_types::display::describe(&i, ty)
        );
    }

    fn assert_not_dynamic(src: &str, name: &str) {
        let (i, _idx, ty) = local_type(src, name);
        assert!(
            !matches!(i.get(ty), Type::Dynamic(_)),
            "expected {name} unfloored in {src}, got {}",
            rigor_types::display::describe(&i, ty)
        );
    }

    fn assert_literal_forgotten(src: &str, name: &str) {
        let (i, _idx, ty) = local_type(src, name);
        assert!(
            !matches!(
                i.get(ty),
                Type::Tuple(_) | Type::Constant(_) | Type::HashShape(_, _)
            ),
            "expected {name} floored in {src}, got {}",
            rigor_types::display::describe(&i, ty)
        );
    }

    fn typer_for(src: &str) -> (CoreIndex, SourceIndex, LoweredAst, Interner) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        (index, source, ast, Interner::new())
    }

    #[test]
    fn mutable_value_floor_is_gradual_wider_and_idempotent() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);

        let string_lit = i.intern(Type::Constant(Scalar::Str("s".into())));
        let floored = typer.mutable_value_floor(&mut i, string_lit);
        assert_ne!(floored, string_lit);
        let Type::Dynamic(facet) = i.get(floored) else {
            panic!("a literal String floors gradual at the top");
        };
        assert!(matches!(
            i.get(*facet),
            Type::Nominal { class, .. }
                if index.class_name_for_id(*class) == Some("String")
        ));
        assert_eq!(typer.mutable_value_floor(&mut i, floored), floored);

        let one = i.int(1);
        let tuple = i.intern(Type::Tuple(vec![one]));
        let floored = typer.mutable_value_floor(&mut i, tuple);
        assert_ne!(floored, tuple);
        assert!(matches!(i.get(floored), Type::Dynamic(_)));
        assert_eq!(typer.mutable_value_floor(&mut i, floored), floored);

        let int_lit = i.int(1);
        assert_eq!(typer.mutable_value_floor(&mut i, int_lit), int_lit);
    }

    #[test]
    fn broken_string_floor_is_fully_gradual() {
        let (i, _idx, ty) = local_type("s = \"\\xff\"\ns.frob!\n", "s");
        assert!(
            matches!(
                i.get(ty),
                Type::Refined { base, refinement }
                    if *refinement == rigor_types::RefinementId::BROKEN_STRING_FLOOR
                        && matches!(i.get(*base), Type::Dynamic(facet) if *facet == i.top())
            ),
            "broken String floors to untyped behind the pin-safety marker, got {}",
            rigor_types::display::describe(&i, ty)
        );
    }

    #[test]
    fn mutable_value_floor_keeps_closed_hash_keys_and_presence() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let members = vec![
            ShapeMember {
                key: ShapeKey::Sym("name".into()),
                value: i.intern(Type::Constant(Scalar::Str("x".into()))),
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Sym("age".into()),
                value: i.int(3),
                optional: true,
            },
        ];
        let shape = i.intern(Type::HashShape(members, false));
        let floored = typer.mutable_value_floor(&mut i, shape);
        let (members, open) = match i.get(floored) {
            Type::HashShape(members, open) => (members.clone(), *open),
            _ => panic!("closed non-empty hash shape keeps its keys"),
        };
        assert!(!open);
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].key, ShapeKey::Sym("name".into()));
        assert!(!members[0].optional);
        assert_eq!(members[1].key, ShapeKey::Sym("age".into()));
        assert!(members[1].optional);
        let untyped = i.untyped();
        assert!(members.iter().all(|m| m.value == untyped));
        assert_eq!(typer.mutable_value_floor(&mut i, floored), floored);

        let empty = i.intern(Type::HashShape(Vec::new(), false));
        let floored_empty = typer.mutable_value_floor(&mut i, empty);
        assert_ne!(floored_empty, empty);
        assert!(matches!(i.get(floored_empty), Type::Dynamic(_)));

        let one = i.int(1);
        let open = i.intern(Type::HashShape(
            vec![ShapeMember {
                key: ShapeKey::Sym("a".into()),
                value: one,
                optional: false,
            }],
            true,
        ));
        let floored_open = typer.mutable_value_floor(&mut i, open);
        assert!(matches!(i.get(floored_open), Type::Dynamic(_)));
    }

    #[test]
    fn mutable_value_floor_union_absorbs_a_held_nominal() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let string_class = index.class_id("String").expect("String registered");
        let nominal = i.intern(Type::Nominal {
            class: string_class,
            args: Vec::new(),
        });
        let literal = i.intern(Type::Constant(Scalar::Str("a".into())));
        let union = Algebra::union(&mut i, &[nominal, literal]);
        assert_eq!(typer.mutable_value_floor(&mut i, union), nominal);
    }

    #[test]
    fn receiver_floor_floors_literal_receivers_and_controls_stay_unfloored() {
        // R1: core-unanswered selector floors the tuple.
        assert_dynamic("a = [1]\na.frob!\n", "a");
        // R3: a nominal receiver never floors.
        assert_not_dynamic("c = ARGV.dup\nc.frob!\n", "c");
        // C1: plain literal, no call.
        assert_not_dynamic("a = [1]\n", "a");
        // C2: answered core call (`size`) leaves the tuple.
        assert_not_dynamic("a = [1]\na.size\n", "a");
        // R9: project definer on a core class.
        assert_dynamic(
            "class Array; def grow! = (self << \"s\"; self); end\na = [1]\na.grow!\n",
            "a",
        );
        // R10: literal send, and the block spelling `ReflectiveCall` reads.
        assert_dynamic("a = [1]\na.send(:frob!)\n", "a");
        assert_dynamic("a = [1]\na.send(:frob!) { }\n", "a");
        // R12 / C12: attribute writes floor on read/write name.
        assert_dynamic("a = [1]\na.zz += 1\n", "a");
        assert_dynamic("a = [1]\na.first += 1\n", "a");
        // Multi-assignment CallTarget (`a.zz, b = 1, 2`).
        assert_dynamic("a = [1]\na.zz, b = 1, 2\n", "a");
    }

    #[test]
    fn per_object_definers_floor_the_target_local() {
        // C4: define_singleton_method.
        assert_dynamic(
            "v = \"v\"\nv.define_singleton_method(:vv) { 1 }\n",
            "v",
        );
        // C5: `def a.da = 1`.
        assert_dynamic("a = \"a\"\ndef a.da = 1\n", "a");
        // `class << a`.
        assert_dynamic("a = [1]\nclass << a\n  def x = 1\nend\n", "a");
    }

    #[test]
    fn hash_shape_floor_keeps_keys_and_floors_values() {
        let (i, _idx, ty) = local_type("h = { name: \"x\" }\nh.frob!\n", "h");
        let (members, open) = match i.get(ty) {
            Type::HashShape(members, open) => (members.clone(), *open),
            _ => panic!("hash shape keeps keys"),
        };
        assert!(!open);
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].key, ShapeKey::Sym("name".into()));
        assert!(matches!(i.get(members[0].value), Type::Dynamic(_)));
    }

    #[test]
    fn frame_floor_and_named_controls() {
        // R5: string eval floors every literal-shape local.
        assert_dynamic("a = [1]\neval(\"a << 's'\")\n", "a");
        assert_dynamic("a = [1]\ninstance_eval(\"1\")\n", "a");
        assert_dynamic("a = [1]\nsend(:instance_eval, \"1\")\n", "a");
        // R6 / R7: literal-name Binding reads floor nothing.
        assert_not_dynamic("a = [1]\nbinding.local_variable_get(:a)\n", "a");
        assert_not_dynamic("a = [1]\nbinding.local_variable_defined?(:a)\n", "a");
        // Computed name floors.
        assert_dynamic(
            "a = [1]\nbinding.local_variable_get(ARGV.first.to_sym)\n",
            "a",
        );
        // C7: a Binding receiver floors every local.
        let (i, _idx, ast, scope) = eval_exit("a = [1]\nb = \"s\"\nbinding.irb\n");
        let _ = ast;
        for name in ["a", "b"] {
            let ty = scope.local(name).expect(name);
            assert!(
                matches!(i.get(ty), Type::Dynamic(_)),
                "{name} floored by binding.irb: {}",
                rigor_types::display::describe(&i, ty)
            );
        }
        // C8: literal-name local_variable_set floors only the named local.
        let (i, _idx, _ast, scope) =
            eval_exit("a = [1]\nc = [2]\nb = binding\nb.local_variable_set(:a, [1, \"s\"])\n");
        assert!(matches!(i.get(scope.local("a").unwrap()), Type::Dynamic(_)));
        assert!(!matches!(i.get(scope.local("c").unwrap()), Type::Dynamic(_)));
        // A Binding passed as a keyword argument floors the frame.
        assert_dynamic(
            "def sink(x:); end\na = [1]\nsink(x: binding)\n",
            "a",
        );
    }

    #[test]
    fn sweep_positions_cover_operands_branches_and_closures() {
        for src in [
            "a = [1]\nputs(a.frob!)\n",
            "a = [1]\nif a.frob!\nend\n",
            "a = [1]\nx = [a.frob!]\n",
            "a = [1]\nx = \"#{a.frob!}\"\n",
            "a = [1]\na&.frob!\n",
            "a = [1]\nputs(c ? a.frob! : 1)\n",
            "a = [1]\n(a.frob!)\n",
            "a = [1]\n(x = 1; a.frob!)\n",
            "a = [1]\n[1].each { a.frob! }\n",
            "a = [1]\nl = -> { a.frob! }\n",
            "a = [1]\nif c\n  a.frob!\nend\n",
            "a = [1]\nbegin\n  a.frob!\nrescue\nend\n",
        ] {
            assert_literal_forgotten(src, "a");
        }
        // A block parameter shadows the outer local (R11).
        assert_not_dynamic("a = [1]\n[[2]].each { |a| a.frob! }\n", "a");
        // A def body is a different frame and is not entered.
        assert_not_dynamic("a = [1]\ndef m\n  a.frob!\nend\n", "a");
        // A folded-dead `if` arm does not floor the continuation.
        assert_not_dynamic("a = [1]\nif false\n  a.frob!\nend\n", "a");
    }

    fn local_ty(src: &str, name: &str) -> (Interner, TypeId) {
        let (i, _idx, ty) = local_type(src, name);
        (i, ty)
    }

    #[test]
    fn yield_statement_floor_keeps_class() {
        let ast = lower(&parse(b"def j\n  s = \"x\"\n  yield s\n  s.upcas\nend\n"));
        assert_eq!(ast.yield_spans().len(), 1, "yield span recorded");
        assert_eq!(ast.yield_spans()[0].1, vec!["s".to_string()]);
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let typer = Typer::with_source(&index, &source);
        let mut i = Interner::new();
        let str_ty = i.intern(Type::Constant(Scalar::Str("x".into())));
        let scope = Scope::new(&i).with_local("s", str_ty);
        let yield_id = ast
            .iter()
            .find_map(|(id, n)| {
                (matches!(n, Node::Statements { kind: rigor_parse::StatementsKind::Inert, .. })
                    && n.span() == ast.yield_spans()[0].0)
                    .then_some(id)
            })
            .expect("yield carrier");
        let after = typer.unmodelled_after_statement(&ast, &mut i, yield_id, &scope, &scope);
        let ty = after.local("s").expect("s bound");
        assert_eq!(
            rigor_types::describe_named(&i, ty, &|c| {
                index.class_name_for_id(c).map(str::to_string)
            }),
            "String",
            "yield floor keeps class"
        );
    }

    #[test]
    fn argument_floor_hand_offs_floor_and_borrow() {
        // Signature-only callees and untyped receivers escape.
        assert_dynamic("a = [1]\nputs a\n", "a");
        assert_dynamic("s = \"abc\"\nputs s\n", "s");
        assert_dynamic("a = [1]\no.keep(k: a)\n", "a");
        assert_dynamic("a = [1]\no.keep(a: a)\n", "a");
        assert_dynamic("s = +\"to_s\"\no.keep(&s)\n", "s");
        // Proven borrows keep the literal.
        assert_not_dynamic("a = [1]\n[0].concat(a)\n", "a");
        assert_not_dynamic("a = [1]\n{ k: 0 }.key?(a)\n", "a");
        assert_not_dynamic("a = [1]\n[[1]].include?(a)\n", "a");
        assert_not_dynamic(
            "def own(x) = x.size\na = [1]\nown(a)\n",
            "a",
        );
        // The returned-parameter callee floors the carrier class (`sink` FP
        // fix): `[1]` -> `Array[Dynamic[top]]`, keeping the Array class.
        let (mut i, index, ty) = local_type("def sink(a) = a\na = [1]\nsink(a)\n", "a");
        let untyped = i.untyped();
        let Type::Nominal { class, args } = i.get(ty) else {
            panic!(
                "sink floor keeps the Array carrier, got {}",
                rigor_types::display::describe(&i, ty)
            );
        };
        assert_eq!(index.class_name_for_id(*class), Some("Array"));
        assert_eq!(args.len(), 1);
        assert_eq!(args[0], untyped);
        // A closed hash shape keeps its keys and presence.
        let (i, ty) = local_ty("h = { a: \"x\" }\nputs h\n", "h");
        let Type::HashShape(members, false) = i.get(ty) else {
            panic!("hash shape kept, got {}", rigor_types::display::describe(&i, ty));
        };
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].key, ShapeKey::Sym("a".into()));
        assert!(!members[0].optional);
        assert!(matches!(i.get(members[0].value), Type::Dynamic(_)));
        // `**h` is a copied splat: the shape keeps its key and floors the slot.
        let (i, ty) = local_ty("h = { k: [1] }\no.keep(**h)\n", "h");
        let Type::HashShape(members, false) = i.get(ty) else {
            panic!("double-splat hash shape kept, got {}", rigor_types::display::describe(&i, ty));
        };
        assert_eq!(members[0].key, ShapeKey::Sym("k".into()));
        assert!(matches!(i.get(members[0].value), Type::Dynamic(_)));
        // A splat tuple keeps arity and floors its slots; a splat String floors.
        let (mut i, ty) = local_ty("a = [1, [2]]\nputs(*a)\n", "a");
        let elems = match i.get(ty) {
            Type::Tuple(elems) => elems.clone(),
            _ => panic!("splat tuple keeps arity, got {}", rigor_types::display::describe(&i, ty)),
        };
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0], i.int(1));
        assert!(matches!(i.get(elems[1]), Type::Dynamic(_)));
        assert_dynamic("s = +\"str\"\nputs(*s)\n", "s");
        // A literal String hand-off without magic comment floors.
        assert_dynamic("s = \"abc\"\nputs s\n", "s");
    }

    #[test]
    fn argument_floor_frozen_proof_keeps_and_shallow_floors() {
        // Deep-frozen String keeps its literal.
        let (i, ty) = local_ty("# frozen_string_literal: true\ns = \"lit\"\nputs s\n", "s");
        assert!(matches!(i.get(ty), Type::Constant(Scalar::Str(s)) if s == "lit"));
        let (i, ty) = local_ty("s = \"lit\".freeze\nputs s\n", "s");
        assert!(matches!(i.get(ty), Type::Constant(Scalar::Str(s)) if s == "lit"));
        // Deep-frozen array (magic comment) keeps its tuple.
        let (i, ty) = local_ty(
            "# frozen_string_literal: true\nt = [\"a\", \"b\"].freeze\nputs t\n",
            "t",
        );
        assert!(matches!(i.get(ty), Type::Tuple(elems) if elems.len() == 2));
        // Shallow-frozen array keeps arity and floors each slot.
        let (i, index, ty) = local_type("t = [\"a\", \"b\"].freeze\nputs t\n", "t");
        let Type::Tuple(elems) = i.get(ty) else {
            panic!("shallow frozen tuple kept, got {}", rigor_types::display::describe(&i, ty));
        };
        for &elem in elems {
            let Type::Dynamic(facet) = i.get(elem) else {
                panic!("slot floored, got {}", rigor_types::display::describe(&i, elem));
            };
            let Type::Nominal { class, args } = i.get(*facet) else {
                panic!("slot facet is the class nominal");
            };
            assert_eq!(index.class_name_for_id(*class), Some("String"));
            assert!(args.is_empty());
        }
        // Shallow-frozen hash keeps keys and floors values to Dynamic[String].
        let (i, ty) = local_ty("h = { k: \"v\" }.freeze\nputs h\n", "h");
        let members = match i.get(ty) {
            Type::HashShape(members, false) => members.clone(),
            _ => panic!("shallow frozen hash kept, got {}", rigor_types::display::describe(&i, ty)),
        };
        assert_eq!(members[0].key, ShapeKey::Sym("k".into()));
        assert!(matches!(i.get(members[0].value), Type::Dynamic(_)));
        // Shallow-frozen tuple keeps its last constant slot.
        let (mut i, ty) = local_ty("t = [[1], 2].freeze\nputs t\n", "t");
        let elems = match i.get(ty) {
            Type::Tuple(elems) => elems.clone(),
            _ => panic!("shallow frozen tuple kept, got {}", rigor_types::display::describe(&i, ty)),
        };
        assert!(matches!(i.get(elems[0]), Type::Dynamic(_)));
        assert_eq!(elems[1], i.int(2));
        // Declined proofs floor: rebound, compound and block-shadowed.
        assert_dynamic("s = \"lit\"\ns = +\"other\"\nputs s\n", "s");
        assert_dynamic("s = \"lit\"\ns += \"more\"\nputs s\n", "s");
        assert_dynamic("s = \"lit\"\n[1].each { |s| s }\nputs s\n", "s");
    }

    #[test]
    fn mutable_value_floor_is_total_wider_and_idempotent() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let string_class = index.class_id("String").expect("String");
        let array_class = index.class_id("Array").expect("Array");
        let one = i.int(1);
        let string_lit = i.intern(Type::Constant(Scalar::Str("a".into())));
        let one_tuple = i.intern(Type::Tuple(vec![one]));
        let shape = i.intern(Type::HashShape(
            vec![ShapeMember {
                key: ShapeKey::Sym("a".into()),
                value: one,
                optional: true,
            }],
            false,
        ));
        let array_one = i.intern(Type::Nominal {
            class: array_class,
            args: vec![one],
        });
        let string_nominal = i.intern(Type::Nominal {
            class: string_class,
            args: Vec::new(),
        });
        let nil = i.nil();
        let samples = vec![string_lit, one_tuple, shape, array_one, string_nominal, one, nil];
        for sample in samples {
            let floored = typer.mutable_value_floor(&mut i, sample);
            let again = typer.mutable_value_floor(&mut i, floored);
            assert_eq!(again, floored, "idempotent");
            // Wider: flooring a union member-wise equals the union of floors.
            let two = i.int(2);
            let union = Algebra::union(&mut i, &[sample, two]);
            let union_floored = typer.mutable_value_floor(&mut i, union);
            let two_floored = typer.mutable_value_floor(&mut i, two);
            let memberwise = Algebra::union(&mut i, &[floored, two_floored]);
            assert_eq!(union_floored, memberwise, "union member-wise");
        }
        // #4031: a tuple element floors to the gradual member alone (no
        // `Dynamic[Integer]` facet, no kept literal).
        let one = i.int(1);
        let tuple = i.intern(Type::Tuple(vec![one]));
        let floored = typer.mutable_value_floor(&mut i, tuple);
        let Type::Dynamic(facet) = i.get(floored) else {
            panic!("tuple floors gradual at the top");
        };
        let facet = *facet;
        let (class, args) = match i.get(facet) {
            Type::Nominal { class, args } => (*class, args.clone()),
            _ => panic!("gradual facet is the carrier"),
        };
        assert_eq!(class, array_class);
        assert_eq!(args, vec![i.untyped()]);
    }

    #[test]
    fn frozen_container_and_splat_floor_keep_shape() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let one = i.int(1);
        let inner = i.intern(Type::Tuple(vec![one]));
        let tuple = i.intern(Type::Tuple(vec![one, inner]));
        let frozen = typer.frozen_container_floor(&mut i, tuple);
        let elems = match i.get(frozen) {
            Type::Tuple(elems) => elems.clone(),
            _ => panic!("frozen container keeps tuple arity"),
        };
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0], one);
        assert!(matches!(i.get(elems[1]), Type::Dynamic(_)));
        // splat_floor on a String takes the mutable-value floor.
        let lit = i.intern(Type::Constant(Scalar::Str("s".into())));
        let floored = typer.splat_floor(&mut i, lit);
        assert!(matches!(i.get(floored), Type::Dynamic(_)));
        // frozen_container_floor on a String leaves it unchanged.
        assert_eq!(typer.frozen_container_floor(&mut i, lit), lit);
    }
}
