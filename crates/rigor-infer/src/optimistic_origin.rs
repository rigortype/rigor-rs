//! Port of `Rigor::Inference::OptimisticOrigin` at the v0.5.1 shape
//! (`reference/rigor/lib/rigor/inference/optimistic_origin.rb`): the total
//! resolver that carries a value's optimistic nil-freeness through the
//! predicate forms a certainty reader asks about.
//!
//! This is the reporting-reader slice: the resolver is total, the cause set and
//! `BoundMark` match the reference, and every `%a{implicitly-returns-nil}`
//! return records a node mark regardless of carrier. The typing readers and
//! narrowing mark preservation stay on the existing type-level wrapper.

use std::collections::HashMap;

use rigor_parse::{Compound, LoweredAst, MultiTarget, MultiTargets, Node, NodeId, OpWriteKind, StatementsKind};
use rigor_types::{Interner, Scalar, Type, TypeId};

use crate::{narrowing::Narrowing, Scope, Typer};

pub(crate) const ANNOTATION: &str = "implicitly-returns-nil";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum OptimisticCause {
    ImplicitlyReturnsNil,
    PluginNilFree,
    Copied,
    Derived,
}

pub(crate) const CAUSE_RANK: [(OptimisticCause, u8); 4] = [
    (OptimisticCause::ImplicitlyReturnsNil, 3),
    (OptimisticCause::PluginNilFree, 2),
    (OptimisticCause::Copied, 1),
    (OptimisticCause::Derived, 0),
];

fn rank(cause: OptimisticCause) -> u8 {
    CAUSE_RANK
        .iter()
        .find_map(|&(c, r)| (c == cause).then_some(r))
        .unwrap_or(0)
}

/// `OptimisticOrigin::BoundMark`: the cause plus what the bound value answers
/// on a miss (actual Ruby nil/true/false as a `TypeId`, or `None` for
/// `UNKNOWN_MISS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BoundMark {
    pub cause: OptimisticCause,
    pub miss: Option<TypeId>,
}

/// `OptimisticOrigin.bound_mark`.
pub(crate) fn bound_mark(cause: OptimisticCause, miss: Option<TypeId>) -> BoundMark {
    BoundMark { cause, miss }
}

/// `OptimisticOrigin.bound_cause`.
pub(crate) fn bound_cause(mark: Option<&BoundMark>) -> Option<OptimisticCause> {
    mark.map(|m| m.cause)
}

/// `OptimisticOrigin.bound_miss`: `None` is `UNKNOWN_MISS`.
pub(crate) fn bound_miss(mark: Option<&BoundMark>) -> Option<TypeId> {
    mark.and_then(|m| m.miss)
}

/// `OptimisticOrigin.join_bound_marks`: an identical mark survives whole;
/// otherwise the stronger cause wins with no recorded answer.
pub(crate) fn join_bound_marks(mine: &BoundMark, other: &BoundMark) -> BoundMark {
    if mine == other {
        *mine
    } else {
        bound_mark(
            stronger_cause(Some(mine.cause), Some(other.cause))
                .unwrap_or(OptimisticCause::Derived),
            None,
        )
    }
}

/// `OptimisticOrigin.stronger_cause`.
pub(crate) fn stronger_cause(
    left: Option<OptimisticCause>,
    right: Option<OptimisticCause>,
) -> Option<OptimisticCause> {
    match (left, right) {
        (None, right) => right,
        (left, None) => left,
        (Some(l), Some(r)) => Some(if rank(r) > rank(l) { r } else { l }),
    }
}

/// `OptimisticOrigin.derived`.
pub(crate) fn derived(cause: Option<OptimisticCause>) -> Option<OptimisticCause> {
    cause.map(|_| OptimisticCause::Derived)
}

/// `OptimisticOrigin.copied`.
pub(crate) fn copied(cause: Option<OptimisticCause>) -> Option<OptimisticCause> {
    cause.map(|c| {
        if c == OptimisticCause::Derived {
            OptimisticCause::Derived
        } else {
            OptimisticCause::Copied
        }
    })
}

/// `OptimisticOrigin.resolve`.
pub(crate) fn resolve(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Option<OptimisticCause> {
    let mut resolver = Resolver {
        ast,
        typer,
        interner,
    };
    resolver.resolve(node, scope)
}

/// `OptimisticOrigin.typing_cause`: `DERIVED` is not a carrier doubt.
pub(crate) fn typing_cause(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Option<OptimisticCause> {
    match resolve(ast, node, scope, typer, interner) {
        Some(OptimisticCause::Derived) => None,
        cause => cause,
    }
}

/// `OptimisticOrigin.miss_answer`: what a marked expression answers on a
/// miss, or `None` for `UNKNOWN_MISS`.
pub(crate) fn miss_answer(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Option<TypeId> {
    if scope.optimistic_origin(node).is_some() {
        return Some(interner.nil());
    }
    match ast.get(node) {
        Node::LocalVariableRead { name, .. } => scope.optimistic_local_miss(name),
        Node::VariableRead { name, .. } if is_ivar(name) => scope.optimistic_ivar_miss(name),
        Node::Call { .. } => miss_answer_of_call(ast, node, scope, typer, interner),
        Node::BeginRescue { body, .. }
            if ast.is_paren_carrier(node) && body.len() > 1 =>
        {
            None
        }
        _ => None,
    }
}

fn miss_answer_of_call(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> Option<TypeId> {
    let Node::Call {
        receiver,
        method,
        has_block,
        safe_nav,
        ..
    } = ast.get(node)
    else {
        return None;
    };
    let receiver = *receiver;
    let method = method.clone();
    let has_block = *has_block;
    let safe_nav = *safe_nav;
    if safe_nav {
        if let Some(receiver) = receiver {
            if resolve(ast, receiver, scope, typer, interner).is_some() {
                return (miss_answer(ast, receiver, scope, typer, interner)
                    == Some(interner.nil()))
                .then(|| interner.nil());
            }
        }
    }
    let operand = nil_question_operand(ast, node, scope, typer);
    let inner = operand.and_then(|p| miss_answer(ast, p, scope, typer, interner));
    let inner = inner?;
    let nil = interner.nil();
    let is_nil = inner == nil;
    let truthy = |ty: TypeId, interner: &Interner| -> bool {
        !matches!(
            interner.get(ty),
            Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false))
        )
    };
    let bool_id = |b: bool, interner: &mut Interner| {
        interner.intern(Type::Constant(Scalar::Bool(b)))
    };
    let _ = has_block;
    match method.as_str() {
        "!" => Some(bool_id(!truthy(inner, interner), interner)),
        "!=" => Some(bool_id(!is_nil, interner)),
        "present?" => {
            let falsey = false;
            Some(bool_id(if truthy(inner, interner) { !falsey } else { falsey }, interner))
        }
        "blank?" => {
            let falsey = true;
            Some(bool_id(if truthy(inner, interner) { !falsey } else { falsey }, interner))
        }
        _ => Some(bool_id(is_nil, interner)),
    }
}

fn is_ivar(name: &str) -> bool {
    name.starts_with('@') && !name.starts_with("@@")
}

fn is_nil_literal(ast: &LoweredAst, id: NodeId) -> bool {
    matches!(ast.get(id), Node::NilLit { .. }) && !ast.paren_unwrapped(id)
}

fn nil_question_operand(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
) -> Option<NodeId> {
    let Node::Call {
        receiver,
        method,
        args,
        has_block,
        ..
    } = ast.get(node)
    else {
        return None;
    };
    if *has_block {
        return None;
    }
    let method = method.as_str();
    if method == "nil?" || method == "!" {
        if args.is_empty() {
            return *receiver;
        }
        return None;
    }
    if (method == "present?" || method == "blank?") && nil_class_declares(method, typer) {
        if args.is_empty() {
            return *receiver;
        }
        return None;
    }
    if matches!(method, "==" | "!=" | "eql?" | "equal?" | "===") && args.len() == 1 {
        let arg = args[0];
        let receiver = (*receiver)?;
        if is_nil_literal(ast, arg) && !is_nil_literal(ast, receiver) {
            return Some(receiver);
        }
        if is_nil_literal(ast, receiver) && !is_nil_literal(ast, arg) {
            return Some(arg);
        }
    }
    let _ = scope;
    None
}

fn nil_class_declares(name: &str, typer: &Typer<'_>) -> bool {
    typer.index.class_has_method("NilClass", name)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PendingKind {
    Local,
    Ivar,
}

type Pending = HashMap<(PendingKind, String), Option<(OptimisticCause, Option<TypeId>)>>;

struct Resolver<'a, 'i> {
    ast: &'a LoweredAst,
    typer: &'a Typer<'i>,
    interner: &'a mut Interner,
}

impl<'a, 'i> Resolver<'a, 'i> {
    fn resolve(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        if let Some(recorded) = scope.optimistic_origin(node) {
            return Some(recorded);
        }
        self.resolve_node(node, scope)
    }

    fn resolve_node(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let ast = self.ast;
        match ast.get(node) {
            Node::LocalVariableRead { name, .. } => scope.optimistic_local(name),
            Node::VariableRead { name, .. } if is_ivar(name) => scope.optimistic_ivar(name),
            Node::LocalVariableWrite { name, value, .. } => {
                let cause = self.resolve(*value, scope);
                stronger_cause(cause, scope.optimistic_local(name))
            }
            Node::InstanceVariableWrite { name, value, .. } => {
                let cause = self.resolve(*value, scope);
                stronger_cause(cause, scope.optimistic_ivar(name))
            }
            Node::VariableWrite { value, .. } | Node::MultiWrite { value, .. } => {
                self.resolve(*value, scope)
            }
            Node::LocalVariableOpWrite { name, value, op, .. } => match op {
                OpWriteKind::Or => {
                    let binding = scope.local(name);
                    let mark = scope.optimistic_local(name);
                    self.resolve_or_write(binding, mark, *value, scope)
                }
                OpWriteKind::And => {
                    let cause = self.resolve(*value, scope);
                    stronger_cause(cause, scope.optimistic_local(name))
                }
                OpWriteKind::Operator(_) => self.resolve_default(node, scope),
            },
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } if matches!(write.op, OpWriteKind::Or | OpWriteKind::And) => {
                let name = write.name.as_str();
                let is_ivar = is_ivar(name);
                let binding = if is_ivar {
                    scope.ivar(name)
                } else if name.starts_with("@@") {
                    scope.cvar(name)
                } else {
                    scope.global(name)
                };
                let mark = if is_ivar {
                    scope.optimistic_ivar(name)
                } else {
                    None
                };
                match write.op {
                    OpWriteKind::Or => self.resolve_or_write(binding, mark, write.value, scope),
                    OpWriteKind::And => {
                        let cause = self.resolve(write.value, scope);
                        stronger_cause(cause, mark)
                    }
                    OpWriteKind::Operator(_) => self.resolve_default(node, scope),
                }
            }
            Node::Logical { left, right, .. } => {
                let left = self.resolve(*left, scope);
                let right = self.resolve(*right, scope);
                stronger_cause(left, right)
            }
            Node::Call { .. } => self.resolve_call(node, scope),
            Node::Statements {
                kind: StatementsKind::Sequence,
                body,
                ..
            } => copied(self.resolve_sequence(body, scope)),
            Node::Statements { .. } => self.resolve_default(node, scope),
            Node::If { .. } => copied(self.resolve_conditional(node, scope)),
            Node::BeginRescue {
                body,
                clauses,
                ensure_body,
                has_else,
                ..
            } => {
                if !clauses.is_empty() || *has_else || !ensure_body.is_empty() {
                    derived(self.resolve_children(node, scope))
                } else {
                    let _ = body;
                    copied(self.resolve_begin_body(node, scope))
                }
            }
            Node::Case { .. } => self.resolve_case(node, scope),
            Node::Definition {
                is_singleton_class: true,
                body,
                ..
            } => self.resolve_class_body(body),
            Node::Definition { .. } => None,
            Node::Lambda { .. } => None,
            Node::ClassDef { body, .. } | Node::ModuleDef { body, .. } => {
                self.resolve_class_body(body)
            }
            _ => self.resolve_default(node, scope),
        }
    }

    fn resolve_default(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        derived(self.resolve_children(node, scope))
    }

    fn resolve_children(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let children = crate::evaluator::children_of(self.ast.get(node));
        let mut cause = None;
        for child in children {
            cause = cause.or_else(|| self.operand(child, scope));
        }
        cause
    }

    fn resolve_write(
        &mut self,
        value: NodeId,
        binding: Option<OptimisticCause>,
        scope: &Scope,
    ) -> Option<OptimisticCause> {
        let cause = self.resolve(value, scope);
        stronger_cause(cause, binding)
    }

    fn resolve_or_write(
        &mut self,
        binding_type: Option<TypeId>,
        binding_mark: Option<OptimisticCause>,
        value: NodeId,
        scope: &Scope,
    ) -> Option<OptimisticCause> {
        if binding_type.is_some_and(|ty| self.always_truthy_type(ty)) {
            if binding_mark.is_none() {
                return None;
            }
            if binding_mark == Some(OptimisticCause::Derived) {
                return Some(OptimisticCause::Derived);
            }
        }
        self.resolve(value, scope)
    }

    fn always_truthy_type(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Constant(scalar) => !matches!(
                scalar,
                Scalar::Nil | Scalar::Bool(false)
            ),
            Type::Nominal { class, .. } => {
                let name = self
                    .typer
                    .index
                    .class_name_for_id(*class)
                    .or_else(|| self.typer.source.class_name_for_id(*class));
                !matches!(name, Some("NilClass" | "FalseClass"))
            }
            Type::Union(members) => members
                .iter()
                .all(|&member| self.always_truthy_type(member)),
            Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Bottom => true,
            _ => false,
        }
    }

    fn resolve_call(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let ast = self.ast;
        let Node::Call {
            receiver,
            method,
            args,
            has_block,
            safe_nav,
            attribute_write,
            block_body,
            ..
        } = ast.get(node)
        else {
            return None;
        };
        let receiver = *receiver;
        let method = method.clone();
        let args = args.clone();
        let has_block = *has_block;
        let safe_nav = *safe_nav;
        let attribute_write = *attribute_write;
        let block_body = block_body.clone();

        if attribute_write {
            if let Some(&rhs) = args.last() {
                if let Some(cause) = self.resolve(rhs, scope) {
                    return Some(cause);
                }
            }
        }
        if let Some(predicate) = nil_question_operand(ast, node, scope, self.typer) {
            return self.resolve(predicate, scope);
        }
        let mut cause = None;
        if safe_nav {
            if let Some(receiver) = receiver {
                cause = self.resolve(receiver, scope);
                if cause.is_some() {
                    return cause;
                }
            }
        } else {
            cause = self.receiver_doubt(receiver, &method, node, scope);
        }
        for argument in args {
            if cause.is_none() {
                cause = self.operand(argument, scope);
            }
        }
        if cause.is_none() && has_block {
            for statement in block_body {
                cause = cause.or_else(|| self.operand(statement, scope));
            }
        }
        derived(cause)
    }

    fn receiver_doubt(
        &mut self,
        receiver: Option<NodeId>,
        method: &str,
        node: NodeId,
        scope: &Scope,
    ) -> Option<OptimisticCause> {
        let receiver = receiver?;
        let cause = self.operand(receiver, scope)?;
        let miss = miss_answer(self.ast, receiver, scope, self.typer, self.interner);
        if miss == Some(self.interner.nil()) && !self.nil_answers(method, node, scope) {
            return None;
        }
        Some(cause)
    }

    /// Conservative `OptimisticOrigin.nil_answers?`: keeping the doubt is the
    /// safe side for a reporting reader, so an unknown source-definer answer
    /// keeps the receiver's doubt (row L1).
    fn nil_answers(&self, _name: &str, _node: NodeId, _scope: &Scope) -> bool {
        true
    }

    fn resolve_sequence(&mut self, body: &[NodeId], scope: &Scope) -> Option<OptimisticCause> {
        let mut pending: Option<Pending> = None;
        for (index, &statement) in body.iter().enumerate() {
            let current = with_pending(scope, pending.as_ref());
            if index == body.len() - 1 {
                return self.operand(statement, &current);
            }
            match self.bindings_after(statement, &current, pending) {
                Ok(next) => pending = next,
                Err(()) => return Some(OptimisticCause::Derived),
            }
        }
        None
    }

    fn resolve_begin_body(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let Node::BeginRescue { body, .. } = self.ast.get(node) else {
            return None;
        };
        let body = body.clone();
        self.resolve_sequence(&body, scope)
    }

    fn resolve_conditional(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let ast = self.ast;
        let Node::If {
            predicate,
            then_body,
            else_body,
            is_unless,
            ..
        } = ast.get(node)
        else {
            return None;
        };
        let predicate = *predicate;
        let then_body = then_body.clone();
        let else_body = else_body.clone();
        let is_unless = *is_unless;
        let pending = match self.bindings_after(predicate, scope, None) {
            Ok(pending) => pending,
            Err(()) => return Some(OptimisticCause::Derived),
        };
        let base = with_pending(scope, pending.as_ref());
        let edges = {
            let mut narrowing = Narrowing::new(self.ast, self.typer, self.interner);
            narrowing.predicate_scopes(predicate, &base)
        };
        let (truthy_arm, falsey_arm) = if is_unless {
            (else_body, then_body)
        } else {
            (then_body, else_body)
        };
        let mut cause = None;
        for (arm, edge) in [(truthy_arm, &edges.truthy), (falsey_arm, &edges.falsey)] {
            if arm.is_empty() {
                continue;
            }
            let arm_cause = self.resolve_arm(&arm, edge);
            cause = stronger_cause(cause, arm_cause);
        }
        cause
    }

    fn resolve_arm(&mut self, body: &[NodeId], scope: &Scope) -> Option<OptimisticCause> {
        if let [only] = body {
            let is_else_carrier = matches!(
                self.ast.get(*only),
                Node::BeginRescue {
                    clauses,
                    ensure_body,
                    has_else: false,
                    ..
                } if clauses.is_empty() && ensure_body.is_empty()
            ) && self.ast.is_else_carrier(*only);
            if matches!(self.ast.get(*only), Node::If { .. }) || is_else_carrier {
                return self.operand(*only, scope);
            }
        }
        copied(self.resolve_sequence(body, scope))
    }

    fn resolve_case(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let ast = self.ast;
        let Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } = ast.get(node)
        else {
            return None;
        };
        let subject = *predicate;
        if let Some(subject) = subject {
            if self.operand(subject, scope).is_some() {
                return Some(OptimisticCause::Derived);
            }
        }
        let branches = branches.clone();
        let else_body = else_body.clone();
        let mut tests = Vec::new();
        let mut bodies = Vec::new();
        for &branch in &branches {
            match ast.get(branch) {
                Node::When { conditions, body, .. } => {
                    tests.extend(conditions.iter().copied());
                    bodies.push(body.clone());
                }
                _ => bodies.push(crate::evaluator::children_of(ast.get(branch))),
            }
        }
        let mut guard_parts: Vec<NodeId> = Vec::new();
        if let Some(subject) = subject {
            guard_parts.push(subject);
        }
        guard_parts.extend(tests.iter().copied());
        let pending = match self.bindings_after_all(&guard_parts, scope) {
            Ok(pending) => pending,
            Err(()) => return Some(OptimisticCause::Derived),
        };
        let inner = with_pending(scope, pending.as_ref());
        if subject.is_some() {
            for test in tests {
                if self.operand(test, &inner).is_some() {
                    return Some(OptimisticCause::Derived);
                }
            }
        }
        for body in bodies {
            if !body.is_empty() && self.resolve_arm(&body, &inner).is_some() {
                return Some(OptimisticCause::Derived);
            }
        }
        if !else_body.is_empty() && self.resolve_arm(&else_body, &inner).is_some() {
            return Some(OptimisticCause::Derived);
        }
        None
    }

    fn resolve_class_body(&self, body: &[NodeId]) -> Option<OptimisticCause> {
        let Some(&last) = body.last() else {
            return None;
        };
        match self.ast.get(last) {
            Node::Definition {
                is_singleton_class: false,
                ..
            }
            | Node::SelfExpr { .. } => None,
            _ => Some(OptimisticCause::Derived),
        }
    }

    fn operand(&mut self, node: NodeId, scope: &Scope) -> Option<OptimisticCause> {
        let ast = self.ast;
        match ast.get(node) {
            Node::IndexWrite {
                receiver,
                indices,
                value,
                compound,
                ..
            } => match compound {
                Compound::Or => None,
                Compound::Op(op) => {
                    if self.nil_answers(op, node, scope) {
                        return self.resolve(node, scope);
                    }
                    let mut cause = None;
                    for child in receiver
                        .iter()
                        .copied()
                        .chain(indices.iter().copied())
                        .chain(std::iter::once(*value))
                    {
                        cause = cause.or_else(|| self.operand(child, scope));
                    }
                    derived(cause)
                }
                Compound::And => self.resolve(node, scope),
            },
            Node::AttrWrite {
                receiver,
                value,
                compound,
                ..
            } => match compound {
                Compound::Or => None,
                Compound::Op(op) => {
                    if self.nil_answers(op, node, scope) {
                        return self.resolve(node, scope);
                    }
                    let mut cause = None;
                    for child in receiver
                        .iter()
                        .copied()
                        .chain(std::iter::once(*value))
                    {
                        cause = cause.or_else(|| self.operand(child, scope));
                    }
                    derived(cause)
                }
                Compound::And => self.resolve(node, scope),
            },
            _ => self.resolve(node, scope),
        }
    }

    fn bindings_after(
        &mut self,
        node: NodeId,
        scope: &Scope,
        pending: Option<Pending>,
    ) -> Result<Option<Pending>, ()> {
        let Some((kind, name, value)) = plain_write(self.ast, node) else {
            if self.binds(node) && self.any_doubt(node, scope) {
                return Err(());
            }
            return Ok(pending);
        };
        if self.binds(value) && self.any_doubt(value, scope) {
            return Err(());
        }
        let cause = self.resolve(value, scope);
        if cause.is_none() && pending.is_none() {
            return Ok(pending);
        }
        let mark = cause.map(|c| {
            (
                c,
                miss_answer(self.ast, value, scope, self.typer, self.interner),
            )
        });
        let mut next = pending.unwrap_or_default();
        next.insert((kind, name), mark);
        Ok(Some(next))
    }

    fn bindings_after_all(
        &mut self,
        parts: &[NodeId],
        scope: &Scope,
    ) -> Result<Option<Pending>, ()> {
        let mut pending: Option<Pending> = None;
        for &part in parts {
            let current = with_pending(scope, pending.as_ref());
            pending = self.bindings_after(part, &current, pending)?;
        }
        Ok(pending)
    }

    fn binds(&self, node: NodeId) -> bool {
        match self.ast.get(node) {
            Node::InstanceVariableWrite { .. } => return true,
            Node::LocalVariableWrite { .. } | Node::LocalVariableOpWrite { .. } => return true,
            Node::MultiWrite { .. } => return true,
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } if is_ivar(&write.name) => return true,
            Node::UnmodeledWrite { names, .. } if !names.is_empty() => return true,
            Node::Definition { .. } | Node::ClassDef { .. } | Node::ModuleDef { .. } => {
                return false
            }
            _ => {}
        }
        crate::evaluator::children_of(self.ast.get(node))
            .into_iter()
            .any(|child| self.binds(child))
    }

    fn any_doubt(&self, node: NodeId, scope: &Scope) -> bool {
        if scope.optimistic_origin(node).is_some() {
            return true;
        }
        match self.ast.get(node) {
            Node::LocalVariableRead { name, .. } if scope.optimistic_local(name).is_some() => {
                return true
            }
            Node::VariableRead { name, .. }
                if is_ivar(name) && scope.optimistic_ivar(name).is_some() =>
            {
                return true
            }
            _ => {}
        }
        crate::evaluator::children_of(self.ast.get(node))
            .into_iter()
            .any(|child| self.any_doubt(child, scope))
    }
}

fn plain_write(ast: &LoweredAst, node: NodeId) -> Option<(PendingKind, String, NodeId)> {
    match ast.get(node) {
        Node::LocalVariableWrite { name, value, .. } => {
            Some((PendingKind::Local, name.clone(), *value))
        }
        Node::InstanceVariableWrite { name, value, .. } => {
            Some((PendingKind::Ivar, name.clone(), *value))
        }
        _ => None,
    }
}

fn with_pending(scope: &Scope, pending: Option<&Pending>) -> Scope {
    let Some(pending) = pending else {
        return scope.clone();
    };
    let mut out = scope.clone();
    for ((kind, name), mark) in pending {
        let Some((cause, miss)) = mark else {
            continue;
        };
        match kind {
            PendingKind::Local => {
                if out.optimistic_local(name).is_none() {
                    out = out.with_optimistic_local(name, Some(*cause), *miss);
                }
            }
            PendingKind::Ivar => {
                if out.optimistic_ivar(name).is_none() {
                    out = out.with_optimistic_ivar(name, Some(*cause), *miss);
                }
            }
        }
    }
    out
}

/// The marks a multiple assignment's right-hand side hands to its slots.
pub(crate) enum DestructuringMarks {
    None,
    Whole(OptimisticCause),
    Slots(HashMap<String, OptimisticCause>),
}

/// `OptimisticOrigin.destructuring_marks` / `destructuring_cause`.
pub(crate) fn destructuring_marks_for(
    ast: &LoweredAst,
    targets: &MultiTargets,
    value: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> DestructuringMarks {
    let literal = matches!(
        ast.get(value),
        Node::ArrayLit { elements, .. }
            if elements.iter().all(|&e| {
                !matches!(ast.get(e), Node::Statements { kind: StatementsKind::Recovered, .. })
            })
    );
    if literal {
        let slots = destructuring_cause_map(ast, targets, value, scope, typer, interner);
        return if slots.is_empty() {
            DestructuringMarks::None
        } else {
            DestructuringMarks::Slots(slots)
        };
    }
    match resolve(ast, value, scope, typer, interner) {
        Some(cause) => DestructuringMarks::Whole(cause),
        None => DestructuringMarks::None,
    }
}

/// The recorded miss answer for every slot a `DestructuringMarks` marks, and
/// the whole-RHS cause when the mark is not element-wise.
pub(crate) fn destructuring_slot_mark(
    ast: &LoweredAst,
    value: NodeId,
    marks: &DestructuringMarks,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> (Option<TypeId>, Option<OptimisticCause>) {
    match marks {
        DestructuringMarks::None => (None, None),
        DestructuringMarks::Whole(cause) => {
            let miss = if miss_answer(ast, value, scope, typer, interner) == Some(interner.nil()) {
                Some(interner.nil())
            } else {
                None
            };
            (miss, Some(*cause))
        }
        DestructuringMarks::Slots(_) => {
            let miss = if literal_destructuring_miss(ast, value, scope, typer, interner) {
                Some(interner.nil())
            } else {
                None
            };
            (miss, None)
        }
    }
}

/// `OptimisticOrigin.destructuring_miss` for a literal array RHS: true when
/// every marked part answers actual nil on a miss, false for UNKNOWN_MISS.
fn literal_destructuring_miss(
    ast: &LoweredAst,
    node: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> bool {
    let literal = matches!(
        ast.get(node),
        Node::ArrayLit { elements, .. }
            if elements.iter().all(|&e| {
                !matches!(ast.get(e), Node::Statements { kind: StatementsKind::Recovered, .. })
            })
    );
    if literal {
        let Node::ArrayLit { elements, .. } = ast.get(node) else {
            unreachable!();
        };
        let elements = elements.clone();
        return elements
            .iter()
            .all(|&element| literal_destructuring_miss(ast, element, scope, typer, interner));
    }
    if resolve(ast, node, scope, typer, interner).is_some() {
        return miss_answer(ast, node, scope, typer, interner) == Some(interner.nil());
    }
    true
}

/// Element-wise causes for a literal array RHS against a target tree.
pub(crate) fn destructuring_cause_map(
    ast: &LoweredAst,
    targets: &MultiTargets,
    value: NodeId,
    scope: &Scope,
    typer: &Typer<'_>,
    interner: &mut Interner,
) -> HashMap<String, OptimisticCause> {
    let mut out = HashMap::new();
    let mut resolver = Resolver {
        ast,
        typer,
        interner,
    };
    destructuring_cause_tree(&mut resolver, targets, value, scope, &mut out);
    out
}

fn destructuring_cause_tree(
    resolver: &mut Resolver<'_, '_>,
    targets: &MultiTargets,
    value: NodeId,
    scope: &Scope,
    out: &mut HashMap<String, OptimisticCause>,
) {
    let ast = resolver.ast;
    let Node::ArrayLit { elements, .. } = ast.get(value) else {
        if let Some(cause) = resolver.resolve(value, scope) {
            collect_all_target_names(targets, &mut |name| {
                out.insert(name.to_string(), cause);
            });
        }
        return;
    };
    let elements = elements.clone();
    let lefts = targets.lefts.len();
    let rights = targets.rights.len();
    let back_start = elements.len().saturating_sub(rights).max(lefts);
    for (i, slot) in targets.lefts.iter().enumerate() {
        if let Some(&element) = elements.get(i) {
            destructuring_slot_cause(resolver, slot, element, scope, out);
        }
    }
    for (i, slot) in targets.rights.iter().enumerate() {
        if let Some(&element) = elements.get(back_start + i) {
            destructuring_slot_cause(resolver, slot, element, scope, out);
        }
    }
}

fn destructuring_slot_cause(
    resolver: &mut Resolver<'_, '_>,
    slot: &MultiTarget,
    element: NodeId,
    scope: &Scope,
    out: &mut HashMap<String, OptimisticCause>,
) {
    match slot {
        MultiTarget::Local { name, .. } | MultiTarget::Ivar { name, .. } => {
            if let Some(cause) = resolver.resolve(element, scope) {
                out.insert(name.clone(), cause);
            }
        }
        MultiTarget::Nested(nested) => {
            destructuring_cause_tree(resolver, nested, element, scope, out);
        }
        _ => {}
    }
}

pub(crate) fn target_names(targets: &MultiTargets) -> Vec<String> {
    let mut names = Vec::new();
    collect_all_target_names(targets, &mut |name| names.push(name.to_string()));
    names
}

fn collect_all_target_names(targets: &MultiTargets, f: &mut impl FnMut(&str)) {
    for slot in targets
        .lefts
        .iter()
        .chain(targets.rest.iter().map(|r| &**r))
        .chain(targets.rights.iter())
    {
        collect_target_name(slot, f);
    }
}

fn collect_target_name(slot: &MultiTarget, f: &mut impl FnMut(&str)) {
    match slot {
        MultiTarget::Local { name, .. } | MultiTarget::Ivar { name, .. } => f(name),
        MultiTarget::Nested(nested) => collect_all_target_names(nested, f),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};
    use rigor_types::Type;

    const PREFIX: &str = "a = 1\nb = 1\nh = 1\nk = 1\nv = 1\nw = 1\nx = 1\ny = 1\n@v = 1\n";

    fn lower_src(src: &str) -> LoweredAst {
        lower(&parse(src.as_bytes()))
    }

    fn lower_expr(expr: &str) -> (LoweredAst, usize) {
        let src = format!("{PREFIX}{expr}");
        (lower(&parse(src.as_bytes())), PREFIX.len())
    }

    fn find_after(
        ast: &LoweredAst,
        start: usize,
        pred: impl Fn(&Node) -> bool,
    ) -> NodeId {
        ast.iter()
            .find_map(|(id, node)| {
                (ast.get(id).span().0 >= start && pred(node)).then_some(id)
            })
            .expect("node after prefix")
    }

    fn find_call(ast: &LoweredAst, start: usize, method: &str) -> NodeId {
        find_after(ast, start, |node| {
            matches!(node, Node::Call { method: m, .. } if m == method)
        })
    }

    #[test]
    fn causes_rank_and_bound_marks_match_the_reference() {
        assert_eq!(CAUSE_RANK[0], (OptimisticCause::ImplicitlyReturnsNil, 3));
        assert_eq!(CAUSE_RANK[3], (OptimisticCause::Derived, 0));
        assert_eq!(
            stronger_cause(
                Some(OptimisticCause::Copied),
                Some(OptimisticCause::ImplicitlyReturnsNil)
            ),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        assert_eq!(
            stronger_cause(None, Some(OptimisticCause::Derived)),
            Some(OptimisticCause::Derived)
        );
        assert_eq!(derived(None), None);
        assert_eq!(
            derived(Some(OptimisticCause::Copied)),
            Some(OptimisticCause::Derived)
        );
        assert_eq!(
            copied(Some(OptimisticCause::Derived)),
            Some(OptimisticCause::Derived)
        );
        assert_eq!(
            copied(Some(OptimisticCause::ImplicitlyReturnsNil)),
            Some(OptimisticCause::Copied)
        );

        let interner = Interner::new();
        let nil = interner.nil();
        let true_ = interner.true_();
        let a = bound_mark(OptimisticCause::ImplicitlyReturnsNil, Some(nil));
        let b = bound_mark(OptimisticCause::ImplicitlyReturnsNil, Some(true_));
        assert_eq!(
            bound_cause(Some(&a)),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        assert_eq!(bound_miss(Some(&a)), Some(nil));
        assert_eq!(join_bound_marks(&a, &a), a);
        let joined = join_bound_marks(&a, &b);
        assert_eq!(joined.cause, OptimisticCause::ImplicitlyReturnsNil);
        assert_eq!(joined.miss, None);
        let stronger = join_bound_marks(
            &bound_mark(OptimisticCause::Copied, None),
            &bound_mark(OptimisticCause::ImplicitlyReturnsNil, Some(nil)),
        );
        assert_eq!(stronger.cause, OptimisticCause::ImplicitlyReturnsNil);
        assert_eq!(stronger.miss, None);
    }

    #[test]
    fn resolves_node_mark_local_ivar_and_default_arm() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let v = interner.int(1);
        let nil = interner.nil();
        let scope = Scope::new(&interner)
            .with_local("v", v)
            .with_ivar("@v", v)
            .with_optimistic_local("v", Some(OptimisticCause::Copied), Some(nil))
            .with_optimistic_ivar("@v", Some(OptimisticCause::ImplicitlyReturnsNil), None);

        let (ast, start) = lower_expr("v\n");
        let read = find_after(&ast, start, |n| {
            matches!(n, Node::LocalVariableRead { name, .. } if name == "v")
        });
        assert_eq!(
            resolve(&ast, read, &scope, &typer, &mut interner),
            Some(OptimisticCause::Copied)
        );

        let (ast, start) = lower_expr("@v\n");
        let ivar = find_after(&ast, start, |n| {
            matches!(n, Node::VariableRead { name, .. } if name == "@v")
        });
        assert_eq!(
            resolve(&ast, ivar, &scope, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );

        let (ast, start) = lower_expr("[v]\n");
        let array = find_after(&ast, start, |n| matches!(n, Node::ArrayLit { .. }));
        assert_eq!(
            resolve(&ast, array, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );

        let (ast, start) = lower_expr("x.itself\n");
        let call = find_call(&ast, start, "itself");
        assert_eq!(
            resolve(&ast, call, &scope, &typer, &mut interner),
            None
        );
        scope.record_optimistic_origin(call, OptimisticCause::ImplicitlyReturnsNil);
        assert_eq!(
            resolve(&ast, call, &scope, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        assert_eq!(
            typing_cause(&ast, call, &scope, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        scope.record_optimistic_origin(call, OptimisticCause::Derived);
        assert_eq!(
            typing_cause(&ast, call, &scope, &typer, &mut interner),
            None
        );
    }

    #[test]
    fn resolves_write_forms_and_logical_operators() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let one = interner.int(1);
        let nil = interner.nil();
        let scope = Scope::new(&interner)
            .with_local("x", one)
            .with_local("v", one)
            .with_local("y", one)
            .with_optimistic_local("v", Some(OptimisticCause::Copied), None)
            .with_optimistic_local("y", Some(OptimisticCause::ImplicitlyReturnsNil), Some(nil));

        let (ast, start) = lower_expr("v = y\n");
        let write = find_after(&ast, start, |n| {
            matches!(n, Node::LocalVariableWrite { name, .. } if name == "v")
        });
        assert_eq!(
            resolve(&ast, write, &scope, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );

        let (ast, start) = lower_expr("x && y\n");
        let logical = find_after(&ast, start, |n| matches!(n, Node::Logical { .. }));
        assert_eq!(
            resolve(&ast, logical, &scope, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        let (ast, start) = lower_expr("v || y\n");
        let logical = find_after(&ast, start, |n| matches!(n, Node::Logical { .. }));
        assert_eq!(
            resolve(&ast, logical, &scope, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );

        let (ast, start) = lower_expr("x ||= y\n");
        let or_write = find_after(&ast, start, |n| {
            matches!(n, Node::LocalVariableOpWrite { op: OpWriteKind::Or, .. })
        });
        assert_eq!(
            resolve(&ast, or_write, &scope, &typer, &mut interner),
            None
        );
        let marked = scope.with_optimistic_local("x", Some(OptimisticCause::Derived), None);
        assert_eq!(
            resolve(&ast, or_write, &marked, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
        let copied = scope.with_optimistic_local("x", Some(OptimisticCause::Copied), None);
        assert_eq!(
            resolve(&ast, or_write, &copied, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );

        let (ast, start) = lower_expr("v &&= x\n");
        let and_write = find_after(&ast, start, |n| {
            matches!(n, Node::LocalVariableOpWrite { op: OpWriteKind::And, .. })
        });
        assert_eq!(
            resolve(&ast, and_write, &scope, &typer, &mut interner),
            Some(OptimisticCause::Copied)
        );
    }

    #[test]
    fn launder_l1_and_nil_predicates_and_safe_navigation() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let int = interner.int(1);
        let nil = interner.nil();
        let true_ = interner.true_();
        let marked_nil = Scope::new(&interner)
            .with_local("v", int)
            .with_optimistic_local(
                "v",
                Some(OptimisticCause::ImplicitlyReturnsNil),
                Some(nil),
            );
        let marked_true = marked_nil.with_optimistic_local(
            "v",
            Some(OptimisticCause::ImplicitlyReturnsNil),
            Some(true_),
        );

        let (ast, start) = lower_expr("v.nil?\n");
        let call = find_call(&ast, start, "nil?");
        assert_eq!(
            resolve(&ast, call, &marked_nil, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        let (ast, start) = lower_expr("!v.nil?\n");
        let call = find_call(&ast, start, "!");
        assert_eq!(
            resolve(&ast, call, &marked_nil, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        let (ast, start) = lower_expr("v == nil\n");
        let call = find_call(&ast, start, "==");
        assert_eq!(
            resolve(&ast, call, &marked_nil, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );
        let (ast, start) = lower_expr("v&.itself\n");
        let call = find_call(&ast, start, "itself");
        assert_eq!(
            resolve(&ast, call, &marked_nil, &typer, &mut interner),
            Some(OptimisticCause::ImplicitlyReturnsNil)
        );

        let (ast, start) = lower_expr("v.to_s\n");
        let call = find_call(&ast, start, "to_s");
        assert_eq!(
            resolve(&ast, call, &marked_nil, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
        // Conservative `nil_answers?` keeps the doubt for a non-nil miss too.
        assert_eq!(
            resolve(&ast, call, &marked_true, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
    }

    #[test]
    fn copies_through_control_flow_and_arms() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let int = interner.int(1);
        let nil = interner.nil();
        let scope = Scope::new(&interner)
            .with_local("a", int)
            .with_local("b", int)
            .with_local("k", int)
            .with_local("v", int)
            .with_local("w", int)
            .with_optimistic_local("a", Some(OptimisticCause::ImplicitlyReturnsNil), Some(nil))
            .with_optimistic_local("v", Some(OptimisticCause::ImplicitlyReturnsNil), Some(nil));

        let (ast, start) = lower_expr("k ? a : b\n");
        let cond = find_after(&ast, start, |n| matches!(n, Node::If { .. }));
        assert_eq!(
            resolve(&ast, cond, &scope, &typer, &mut interner),
            Some(OptimisticCause::Copied)
        );
        let derived = scope.with_optimistic_local("a", Some(OptimisticCause::Derived), None);
        assert_eq!(
            resolve(&ast, cond, &derived, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );

        let (ast, start) = lower_expr("begin\n  w = v\n  w\nend\n");
        let begin = find_after(&ast, start, |n| matches!(n, Node::BeginRescue { .. }));
        assert_eq!(
            resolve(&ast, begin, &scope, &typer, &mut interner),
            Some(OptimisticCause::Copied)
        );

        let (ast, start) = lower_expr("begin\n  a\nrescue StandardError\n  b\nend\n");
        let begin = find_after(&ast, start, |n| {
            matches!(n, Node::BeginRescue { clauses, .. } if !clauses.is_empty())
        });
        assert_eq!(
            resolve(&ast, begin, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );

        let (ast, start) = lower_expr("case k\nwhen true then a\nelse b\nend\n");
        let case = find_after(&ast, start, |n| matches!(n, Node::Case { .. }));
        assert_eq!(
            resolve(&ast, case, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
        let (ast, start) = lower_expr("case\nwhen true then a\nelse b\nend\n");
        let case = find_after(&ast, start, |n| matches!(n, Node::Case { .. }));
        assert_eq!(
            resolve(&ast, case, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
    }

    #[test]
    fn l4_arm_k_and_rule_o1() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let int = interner.int(1);
        let scope = Scope::new(&interner)
            .with_local("h", int)
            .with_local("k", int)
            .with_local("v", int)
            .with_optimistic_local("v", Some(OptimisticCause::ImplicitlyReturnsNil), None);

        let ast = lower_src("def f = v\n");
        let def = ast
            .iter()
            .find_map(|(id, n)| {
                matches!(n, Node::Definition { is_singleton_class: false, .. }).then_some(id)
            })
            .unwrap();
        assert_eq!(resolve(&ast, def, &scope, &typer, &mut interner), None);
        let ast = lower_src("-> { v }\n");
        let lambda = ast
            .iter()
            .find_map(|(id, n)| matches!(n, Node::Lambda { .. }).then_some(id))
            .unwrap();
        assert_eq!(resolve(&ast, lambda, &scope, &typer, &mut interner), None);

        let ast = lower_src("class C\n  def x = 1\nend\n");
        let class = ast
            .iter()
            .find_map(|(id, n)| matches!(n, Node::ClassDef { .. }).then_some(id))
            .unwrap();
        assert_eq!(resolve(&ast, class, &scope, &typer, &mut interner), None);
        let ast = lower_src("module M\n  self\nend\n");
        let module = ast
            .iter()
            .find_map(|(id, n)| matches!(n, Node::ModuleDef { .. }).then_some(id))
            .unwrap();
        assert_eq!(resolve(&ast, module, &scope, &typer, &mut interner), None);
        let ast = lower_src("class C\n  v\nend\n");
        let class = ast
            .iter()
            .find_map(|(id, n)| matches!(n, Node::ClassDef { .. }).then_some(id))
            .unwrap();
        assert_eq!(
            resolve(&ast, class, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );

        let (ast, start) = lower_expr("h[k] ||= v\n");
        let write = find_after(&ast, start, |n| {
            matches!(n, Node::IndexWrite { compound: Compound::Or, .. })
        });
        assert_eq!(
            operand_for_test(&ast, write, &scope, &typer, &mut interner),
            None
        );
        let (ast, start) = lower_expr("h[k] += v\n");
        let write = find_after(&ast, start, |n| {
            matches!(n, Node::IndexWrite { compound: Compound::Op(_), .. })
        });
        assert_eq!(
            operand_for_test(&ast, write, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
    }

    fn operand_for_test(
        ast: &LoweredAst,
        node: NodeId,
        scope: &Scope,
        typer: &Typer<'_>,
        interner: &mut Interner,
    ) -> Option<OptimisticCause> {
        let mut resolver = Resolver {
            ast,
            typer,
            interner,
        };
        resolver.operand(node, scope)
    }

    #[test]
    fn miss_answers_follow_the_predicate_shapes() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let int = interner.int(1);
        let nil = interner.nil();
        let true_ = interner.true_();
        let false_ = interner.false_();
        let scope = Scope::new(&interner)
            .with_local("v", int)
            .with_optimistic_local(
                "v",
                Some(OptimisticCause::ImplicitlyReturnsNil),
                Some(nil),
            );

        let (ast, start) = lower_expr("v\n");
        let read = find_after(&ast, start, |n| {
            matches!(n, Node::LocalVariableRead { name, .. } if name == "v")
        });
        assert_eq!(
            miss_answer(&ast, read, &scope, &typer, &mut interner),
            Some(nil)
        );

        let (ast, start) = lower_expr("v.nil?\n");
        let call = find_call(&ast, start, "nil?");
        assert_eq!(
            miss_answer(&ast, call, &scope, &typer, &mut interner),
            Some(true_)
        );
        let (ast, start) = lower_expr("!v.nil?\n");
        let call = find_call(&ast, start, "!");
        assert_eq!(
            miss_answer(&ast, call, &scope, &typer, &mut interner),
            Some(false_)
        );
        let (ast, start) = lower_expr("v != nil\n");
        let call = find_call(&ast, start, "!=");
        assert_eq!(
            miss_answer(&ast, call, &scope, &typer, &mut interner),
            Some(false_)
        );
        let (ast, start) = lower_expr("v == nil\n");
        let call = find_call(&ast, start, "==");
        assert_eq!(
            miss_answer(&ast, call, &scope, &typer, &mut interner),
            Some(true_)
        );

        let (ast, start) = lower_expr("v&.itself\n");
        let call = find_call(&ast, start, "itself");
        assert_eq!(
            miss_answer(&ast, call, &scope, &typer, &mut interner),
            Some(nil)
        );
        let true_miss = scope.with_optimistic_local(
            "v",
            Some(OptimisticCause::ImplicitlyReturnsNil),
            Some(true_),
        );
        assert_eq!(
            miss_answer(&ast, call, &true_miss, &typer, &mut interner),
            None
        );

        let (ast, start) = lower_expr("x.itself\n");
        let call = find_call(&ast, start, "itself");
        let unmarked = Scope::new(&interner).with_local("x", int);
        assert_eq!(
            miss_answer(&ast, call, &unmarked, &typer, &mut interner),
            None
        );
        unmarked.record_optimistic_origin(call, OptimisticCause::ImplicitlyReturnsNil);
        assert_eq!(
            miss_answer(&ast, call, &unmarked, &typer, &mut interner),
            Some(nil)
        );
    }

    #[test]
    fn destructuring_marks_literal_and_whole_rhs() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let int = interner.int(1);
        let nil = interner.nil();
        let scope = Scope::new(&interner)
            .with_local("a", int)
            .with_local("x", int)
            .with_local("y", int)
            .with_optimistic_local("a", Some(OptimisticCause::ImplicitlyReturnsNil), Some(nil));

        let (ast, start) = lower_expr("x, y = a, 1\n");
        let write = find_after(&ast, start, |n| matches!(n, Node::MultiWrite { .. }));
        let (targets, value) = match ast.get(write) {
            Node::MultiWrite { targets, value, .. } => (targets, *value),
            _ => unreachable!(),
        };
        let marks = destructuring_marks_for(&ast, targets, value, &scope, &typer, &mut interner);
        let DestructuringMarks::Slots(slots) = &marks else {
            panic!("expected element-wise marks");
        };
        assert_eq!(slots.get("x"), Some(&OptimisticCause::ImplicitlyReturnsNil));
        assert_eq!(slots.get("y"), None);
        let (miss, _) = destructuring_slot_mark(&ast, value, &marks, &scope, &typer, &mut interner);
        assert_eq!(miss, Some(nil));

        let (ast, start) = lower_expr("x, y = a\n");
        let write = find_after(&ast, start, |n| matches!(n, Node::MultiWrite { .. }));
        let (targets, value) = match ast.get(write) {
            Node::MultiWrite { targets, value, .. } => (targets, *value),
            _ => unreachable!(),
        };
        let marks = destructuring_marks_for(&ast, targets, value, &scope, &typer, &mut interner);
        assert!(matches!(
            marks,
            DestructuringMarks::Whole(OptimisticCause::ImplicitlyReturnsNil)
        ));
    }

    #[test]
    fn derived_types_are_doubtful_only_for_any_doubt() {
        let index = CoreIndex::new();
        let typer = Typer::new(&index);
        let mut interner = Interner::new();
        let ty = interner.int(1);
        let (ast, start) = lower_expr("v\n");
        let read = find_after(&ast, start, |n| {
            matches!(n, Node::LocalVariableRead { name, .. } if name == "v")
        });
        let base = Scope::new(&interner).with_local("v", ty);
        let scope = base.with_optimistic_local("v", Some(OptimisticCause::Derived), None);
        assert_eq!(
            typing_cause(&ast, read, &scope, &typer, &mut interner),
            None
        );
        assert_eq!(
            resolve(&ast, read, &scope, &typer, &mut interner),
            Some(OptimisticCause::Derived)
        );
        assert!(matches!(interner.get(ty), Type::Constant(_)));
    }
}
