//! ADR-0047 S5: the reference `inference/narrowing.rb` predicate-edge analyser,
//! in shadow.
//!
//! This module is deliberately a *scope* analyser, not a diagnostic consumer.
//! Given the scope a predicate leaves, it answers the truthy-edge and
//! falsey-edge scopes for the S5 catalogue: bare truthiness, `!`, `nil?`,
//! `is_a?` / `kind_of?` / `instance_of?`, `===`, safe navigation, and the
//! boolean / conditional composition forms. Everything outside that catalogue
//! is reported unsupported so the evaluator can keep its explicit
//! `narrowing_edges` defer marker rather than silently guessing.

use std::collections::HashSet;

use rigor_index::ClassOrdering;
use rigor_parse::{LoweredAst, Node, NodeId, StatementsKind};
use rigor_types::{Interner, Scalar, Type, TypeId};

use crate::{
    Typer,
    scope::{BotGuardSubject, ChainReceiverKind, Scope, combinator_union},
};

/// The public result of `Narrowing.predicate_scopes`: the two edge scopes and
/// whether the predicate shape belongs to the portion of the catalogue this
/// slice ports. An unsupported shape still returns the entry scope twice —
/// exactly the reference's no-narrowing fallback — but the evaluator records
/// its defer step so the shadow report can distinguish "ported, no narrowing"
/// from "not ported yet".
#[derive(Clone)]
pub(crate) struct PredicateEdges {
    pub truthy: Scope,
    pub falsey: Scope,
    pub supported: bool,
}

/// Internal three-way answer. `Identity` and `Unsupported` produce the same
/// scopes; only the first means "the reference analyser recognises this shape
/// but has nothing to narrow here".
#[derive(Clone, Copy, PartialEq, Eq)]
enum LegacyGuardMeet {
    Keep,
    Bot,
    Widened,
}

enum LegacyClassGuardTarget {
    Local {
        name: String,
        class: String,
        exact: bool,
        mintable: bool,
    },
    Chain {
        root: String,
        method: String,
        class: String,
        exact: bool,
        mintable: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseMeet {
    Keep,
    Bot,
    Widened,
    Unread,
}

#[derive(Clone, PartialEq, Eq)]
enum LegacyGuardFact {
    Narrowed(String),
    Bot,
    Widened,
}

enum Analysis {
    Edges(Scope, Scope),
    /// Real edge scopes whose construction depended on a subshape outside
    /// the ported catalogue. They are useful to the shadow evaluator, but
    /// the public support bit must stay false so the defer marker is honest.
    PartialEdges(Scope, Scope),
    Identity,
    Unsupported,
}

/// `when_regex_condition_kind` (`narrowing.rb:640`): how a `when`
/// condition's `===` can touch the match globals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhenRegexKind {
    /// A `RegularExpressionNode` literal, whose match the clause's shared
    /// unconditional groups describe.
    Literal,
    /// Any other condition that may be a Regexp or run one, whose `===`
    /// outcome for the globals is unknown.
    MayMatch,
    /// A condition whose `===` and evaluation run no match, leaving the
    /// globals as the earlier conditions left them.
    Neutral,
}

/// `when_regex_condition_scopes` (`narrowing.rb:664`): `[body_path,
/// failed_scope]` for one `when` condition of a mixed clause, `failed`
/// being the globals state the conditions before it left.
fn when_regex_condition_scopes(
    kind: WhenRegexKind,
    failed: &Scope,
    truthy: &Scope,
    falsey: &Scope,
    empty_truthy: &Scope,
    empty_falsey: &Scope,
    interner: &mut Interner,
) -> (Scope, Scope) {
    match kind {
        WhenRegexKind::Literal => (truthy.clone(), falsey.clone()),
        // The reference's `:interpolated` arm; every recovered or unknown
        // condition reads `:may_match` here (see
        // `when_regex_condition_kind`).
        WhenRegexKind::MayMatch => (
            empty_truthy.join(failed, interner),
            failed.join(empty_falsey, interner),
        ),
        WhenRegexKind::Neutral => (failed.clone(), failed.clone()),
    }
}

impl Analysis {
    fn edges_or_identity(self, scope: &Scope) -> (Scope, Scope) {
        match self {
            Self::Edges(truthy, falsey) | Self::PartialEdges(truthy, falsey) => {
                (truthy, falsey)
            }
            Self::Identity | Self::Unsupported => (scope.clone(), scope.clone()),
        }
    }

    fn supported(&self) -> bool {
        !matches!(self, Self::PartialEdges(..) | Self::Unsupported)
    }

    fn reverse(self) -> Self {
        match self {
            Self::Edges(truthy, falsey) => Self::Edges(falsey, truthy),
            Self::PartialEdges(truthy, falsey) => Self::PartialEdges(falsey, truthy),
            other => other,
        }
    }

    fn with_support(self, supported: bool) -> Self {
        match (self, supported) {
            (Self::Edges(truthy, falsey), false) => Self::PartialEdges(truthy, falsey),
            (other, _) => other,
        }
    }
}

/// One receiver binding a predicate can rewrite (`narrowing.rb`'s
/// `ReceiverSlot`). Names include sigils for `@ivar` and `$global`; constants
/// use the reference's spelling key, with a leading `::` preserved.
#[derive(Clone)]
struct ReceiverSlot {
    kind: SlotKind,
    name: String,
    current: TypeId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotKind {
    Local,
    Ivar,
    Global,
    Constant,
}

#[derive(Clone, Copy)]
enum IntCmp {
    Lt,
    Le,
    Gt,
    Ge,
}

/// `match_receiver_edges`' answer (narrowing.rb:1860): which of a match
/// operator's edges the receiver lets the analysis narrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchEdges {
    /// `:both` — the receiver's `=~` sets `$~` on either outcome.
    Both,
    /// `:match` — only the match edge is provable; the other is forgotten.
    Match,
    /// No gate held (the `else` of `gated_regex_match_edges`): both edges
    /// keep only the forget.
    None,
}

/// `match_member_kind` (narrowing.rb:1919), reduced to the kinds the port's
/// lattice names. `Other` is the reference's unclassifiable member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchKind {
    String,
    Symbol,
    Nil,
    Dynamic,
    Other,
}

/// `STRING_MATCH_KINDS` (narrowing.rb:1875).
const STRING_MATCH_KINDS: &[MatchKind] = &[MatchKind::String, MatchKind::Symbol];

/// `match_operator_edges` (narrowing.rb:1883): `recv =~ pattern`'s match
/// edge is the truthy one; a receiver that is none of the known kinds keeps
/// it (`:match`), exactly as every `=~` did before #1494.
fn match_operator_edges(kinds: &[MatchKind]) -> Option<MatchEdges> {
    if kinds.iter().all(|kind| STRING_MATCH_KINDS.contains(kind)) {
        return Some(MatchEdges::Both);
    }
    Some(MatchEdges::Match)
}

/// `not_match_operator_edges` (narrowing.rb:1893): `recv !~ pattern`'s match
/// edge is the falsey one, which a receiver whose `=~` is not the caller's
/// match also reaches, so it is kept only when every member is a String, a
/// Symbol, nil, or a `Dynamic` that may hold only those.
fn not_match_operator_edges(kinds: &[MatchKind]) -> Option<MatchEdges> {
    if kinds.iter().all(|kind| STRING_MATCH_KINDS.contains(kind)) {
        return Some(MatchEdges::Both);
    }
    if kinds
        .iter()
        .all(|kind| STRING_MATCH_KINDS.contains(kind) || matches!(kind, MatchKind::Nil | MatchKind::Dynamic))
    {
        return Some(MatchEdges::Match);
    }
    None
}

impl SlotKind {
    fn bot_subject(self) -> BotGuardSubject {
        match self {
            Self::Local => BotGuardSubject::Local,
            Self::Ivar => BotGuardSubject::Ivar,
            Self::Global => BotGuardSubject::Global,
            Self::Constant => BotGuardSubject::Constant,
        }
    }
}

/// The reference analyser, parameterised by the lowered tree and the existing
/// expression typer. `Typer::type_of` is used only where the reference reads
/// `scope.type_of` (a chain receiver, an unbound global, or a conditional arm);
/// it never becomes a consumer of the shadow result.
pub(crate) struct Narrowing<'a, 'i, 'm> {
    ast: &'a LoweredAst,
    typer: &'a Typer<'i>,
    interner: &'m mut Interner,
    /// The class-ivar and program-global seed tables used only to resolve a
    /// `case` subject slot when the method-local scope has no binding yet.
    case_ivar_types: Option<&'m [(String, TypeId)]>,
    case_global_types: Option<&'m [(String, TypeId)]>,
}

impl<'a, 'i, 'm> Narrowing<'a, 'i, 'm> {
    pub(crate) fn new(
        ast: &'a LoweredAst,
        typer: &'a Typer<'i>,
        interner: &'m mut Interner,
    ) -> Self {
        Self {
            ast,
            typer,
            interner,
            case_ivar_types: None,
            case_global_types: None,
        }
    }

    pub(crate) fn with_case_types(
        mut self,
        ivars: Option<&'m [(String, TypeId)]>,
        globals: Option<&'m [(String, TypeId)]>,
    ) -> Self {
        self.case_ivar_types = ivars;
        self.case_global_types = globals;
        self
    }

    fn case_ivar_type(&self, name: &str) -> Option<TypeId> {
        self.case_ivar_types
            .and_then(|entries| entries.iter().find(|(n, _)| n == name).map(|(_, ty)| *ty))
    }

    fn case_global_type(&self, name: &str) -> Option<TypeId> {
        self.case_global_types
            .and_then(|entries| entries.iter().find(|(n, _)| n == name).map(|(_, ty)| *ty))
    }

    /// `Narrowing.predicate_scopes` (`narrowing.rb:438`).
    pub(crate) fn predicate_scopes(&mut self, node: NodeId, scope: &Scope) -> PredicateEdges {
        let analysis = self.analyse(node, scope);
        let supported = analysis.supported();
        let (mut truthy, mut falsey) = analysis.edges_or_identity(scope);
        if !self.is_legacy_chain_guard_tree(node) {
            for name in crate::evaluator::local_read_names_in(self.ast, node) {
                if scope.has_chain_class_narrowing_rooted_at_local(&name) {
                    truthy = truthy.without_chain_class_narrowings_rooted_at_local(&name);
                    falsey = falsey.without_chain_class_narrowings_rooted_at_local(&name);
                }
            }
        }
        PredicateEdges {
            truthy: truthy.without_class_assertions(),
            falsey: falsey.without_class_assertions(),
            supported,
        }
    }

    fn is_legacy_chain_guard_tree(&self, node: NodeId) -> bool {
        if matches!(
            self.legacy_class_guard_target(node),
            Some(LegacyClassGuardTarget::Chain { .. })
        ) {
            return true;
        }
        match self.ast.get(node) {
            Node::Logical { left, right, .. } => {
                self.is_legacy_chain_guard_tree(*left)
                    && self.is_legacy_chain_guard_tree(*right)
            }
            Node::Call {
                receiver: Some(receiver),
                method,
                args,
                block_body,
                safe_nav: false,
                ..
            } if method == "!" && args.is_empty() && block_body.is_empty() => {
                self.is_legacy_chain_guard_tree(*receiver)
            }
            _ => false,
        }
    }

    /// `Narrowing.case_when_scopes` (`narrowing.rb:492`) for the S5 class /
    /// singleton-literal / range / regexp conditions. Numeric literal and
    /// integer-range refinement are outside S5; when one appears the scopes
    /// still take the conservative unread-condition answer and `supported`
    /// is false, so the defer marker remains visible. The clause body's
    /// match globals are S11b's: `apply_when_regex_globals` binds them, so
    /// a regexp condition no longer defers the clause.
    pub(crate) fn case_when_scopes(
        &mut self,
        subject: NodeId,
        conditions: &[NodeId],
        scope: &Scope,
    ) -> (Scope, Scope, bool) {
        let has_regexp = conditions
            .iter()
            .any(|&condition| self.regexp_literal(condition));
        // C1 (`narrowing.rb:520`): `case x when /re/` runs `/re/ === x`,
        // which sets the regex match-data globals exactly as a successful
        // `=~` does. Applied even when the subject is not a narrowable
        // read; the falsey scope keeps the entry globals (a later clause
        // may match a different regex).
        let globals_body = self.apply_when_regex_globals(conditions, scope);
        let Some(slot) = self.case_subject_slot(subject, scope) else {
            return (globals_body, scope.clone(), !has_regexp);
        };
        let (body_type, falsey_type, covered) = self.case_when_types(slot.current, conditions);
        let class_names = self.bot_guard_class_names(conditions);
        let mut body = self.narrow_guarded_slot(&globals_body, &slot, body_type);
        body = self.record_bot_guard(body, &slot, body_type, &class_names);
        if slot.kind == SlotKind::Local {
            if let [condition] = conditions {
                let condition = *condition;
                if let Some(class_name) = self
                    .typer
                    .resolved_static_constant(self.ast, condition, self.ast.get(condition).span())
                {
                    if class_names.len() == 1
                        && matches!(self.interner.get(slot.current), Type::Dynamic(_) | Type::Top)
                    {
                        body = body.with_class_narrowing(&slot.name, &class_name, condition);
                    }
                }
            }
        }
        let falsey = self.narrow_guarded_slot(scope, &slot, falsey_type);
        let mut falsey = self.record_bot_guard(falsey, &slot, falsey_type, &class_names);
        if slot.kind == SlotKind::Local
            && !matches!(
                self.interner.get(slot.current),
                Type::Dynamic(_) | Type::Top | Type::Bottom
            )
        {
            let marker = class_names
                .first()
                .cloned()
                .unwrap_or_else(|| "Integer".to_string());
            let mut any_unread = false;
            let mut any_widened = false;
            let mut all_bot = true;
            let mut met_any = false;
            let mut fully_narrowable = true;
            let mut covers = false;
            for &condition in conditions {
                if matches!(
                    self.ast.get(condition),
                    Node::Range { .. } | Node::RegexpLit { .. }
                ) {
                    fully_narrowable = false;
                }
                match self.legacy_case_meet(slot.current, condition) {
                    CaseMeet::Unread => {
                        any_unread = true;
                        fully_narrowable = false;
                    }
                    CaseMeet::Keep => {
                        met_any = true;
                        all_bot = false;
                    }
                    CaseMeet::Bot => {
                        met_any = true;
                    }
                    CaseMeet::Widened => {
                        met_any = true;
                        any_widened = true;
                        all_bot = false;
                    }
                }
                if self.legacy_case_covers(slot.current, condition) {
                    covers = true;
                }
            }
            if any_widened || (any_unread && met_any) {
                body = body.with_widened_class_guard(&slot.name);
            } else if met_any && all_bot {
                body = body.with_bot_guard_classes(
                    BotGuardSubject::Local,
                    &slot.name,
                    std::slice::from_ref(&marker),
                );
            }
            if fully_narrowable && covers {
                falsey = falsey.with_bot_guard_classes(
                    BotGuardSubject::Local,
                    &slot.name,
                    std::slice::from_ref(&marker),
                );
            }
        }
        (body.without_class_assertions(), falsey.without_class_assertions(), covered)
    }

    /// `apply_when_regex_globals` (`narrowing.rb:617`): the body edge of a
    /// `when` clause with regexp literal conditions narrows the match-data
    /// globals as a `=~` match edge does. With multiple regex conditions
    /// only `$~`/`$&` are safely non-nil (numbered groups whose presence
    /// differs per alternative stay unbound); a MIXED clause (`when /a/,
    /// "lit"`, issue #1474) is entered through each condition's own `===`
    /// outcome, so the body joins the globals of every way in — a regex
    /// literal's truthy edge, the falsey edge of the regex literals that
    /// failed before it, the entry where none ran, and the unknown-match
    /// edges of a condition that may be or run a Regexp.
    fn apply_when_regex_globals(&mut self, conditions: &[NodeId], scope: &Scope) -> Scope {
        let regexes: Vec<(String, bool)> = conditions
            .iter()
            .filter_map(|&condition| self.regexp_literal_pattern(condition))
            .collect();
        if regexes.is_empty() {
            return scope.clone();
        }
        let analysis = if let [(source, extended)] = regexes.as_slice() {
            crate::regex_groups::analyze(source, *extended)
        } else {
            None
        };
        let unconditional = crate::regex_groups::required_indices(analysis.as_ref());
        let (truthy, falsey) =
            self.regex_match_predicate_scopes(scope, &unconditional, analysis.as_ref());
        if regexes.len() == conditions.len() {
            return truthy;
        }
        let empty = std::collections::BTreeSet::new();
        let (empty_truthy, empty_falsey) = self.regex_match_predicate_scopes(scope, &empty, None);
        let mut failed = scope.clone();
        let mut paths: Vec<Scope> = Vec::with_capacity(conditions.len());
        for &condition in conditions {
            let kind = self.when_regex_condition_kind(condition);
            let (path, next_failed) = when_regex_condition_scopes(
                kind,
                &failed,
                &truthy,
                &falsey,
                &empty_truthy,
                &empty_falsey,
                self.interner,
            );
            paths.push(path);
            failed = next_failed;
        }
        let mut joined = paths.remove(0);
        for path in paths {
            joined = joined.join(&path, self.interner);
        }
        joined
    }

    /// `when_regex_condition_kind` (`narrowing.rb:646`): how one `when`
    /// condition's `===` can touch the match globals. The reference's
    /// `:interpolated` (an interpolated regexp literal, a definite match
    /// with unknown groups) lowers through the generic recovery carrier,
    /// which the arena cannot tell from other recovered residue — every
    /// such condition reads as `:may_match`, the join-with-failed answer,
    /// the conservative middle of the two.
    fn when_regex_condition_kind(&mut self, condition: NodeId) -> WhenRegexKind {
        if self.regexp_literal(condition) {
            return WhenRegexKind::Literal;
        }
        match self.ast.get(condition) {
            // `Operands.keep_literal?`: a non-regexp literal runs no match.
            shaped if crate::match_rebinding::is_keep_literal(shaped) => WhenRegexKind::Neutral,
            // `Operands.pattern_value?` / `MatchRebinding.may_match?`:
            // anything else (`when re`, `when x`, a recovered carrier) may
            // be or run a Regexp.
            _ => WhenRegexKind::MayMatch,
        }
    }

    /// The pattern source and extended flag of a regexp literal condition.
    fn regexp_literal_pattern(&self, condition: NodeId) -> Option<(String, bool)> {
        match self.ast.get(condition) {
            Node::RegexpLit { source, extended, .. } => Some((source.clone(), *extended)),
            _ => None,
        }
    }

    /// `analyse` / `analyse_shape` (`narrowing.rb:730/:772`). The shapes not
    /// in the S5 catalogue return `Unsupported`; recognised shapes with no
    /// binding or a malformed call return `Identity`, matching the reference's
    /// nil analyser result without hiding that the shape itself was ported.
    /// `analyse` (`narrowing.rb:730`): the shape analysis, then the
    /// LastLine condition binding — a condition whose value is a
    /// `gets`-family reader's binds `$_` on each edge to the line the
    /// reader returned (`LastLine.predicate_scopes`, :733).
    fn analyse(&mut self, node: NodeId, scope: &Scope) -> Analysis {
        let analysis = self.analyse_shape(node, scope);
        if let Some(reader) = self.last_line_condition(node) {
            return self.apply_last_line_predicate(reader, scope, analysis);
        }
        analysis
    }

    /// `last_line_condition` (`narrowing.rb:760`): the reader call a
    /// condition's value is — the bare call, or the value a condition's
    /// write stores (`while gets`, `if (line = gets)`).
    fn last_line_condition(&self, node: NodeId) -> Option<NodeId> {
        match self.ast.get(node) {
            Node::Call { method, .. }
                if matches!(method.as_str(), "gets" | "readline") =>
            {
                Some(node)
            }
            Node::LocalVariableWrite { value, .. }
            | Node::InstanceVariableWrite { value, .. }
            | Node::VariableWrite { value, .. } => match self.ast.get(*value) {
                Node::Call { method, .. }
                    if matches!(method.as_str(), "gets" | "readline") =>
                {
                    Some(*value)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// `LastLine.predicate_scopes` (`last_line.rb:114`): the shape's edges
    /// with `$_` bound on each to the line the reader returned, narrowed as
    /// that value is — `String` on the truthy edge and `nil` on the falsey
    /// one for `gets`. A safe-navigation call answers nil without reading
    /// when its receiver is nil, so its falsey edge keeps the entry binding.
    fn apply_last_line_predicate(
        &mut self,
        reader: NodeId,
        scope: &Scope,
        analysis: Analysis,
    ) -> Analysis {
        let Some(name) = self.reads_line(reader, scope) else {
            return analysis;
        };
        let safe_nav = matches!(self.ast.get(reader), Node::Call { safe_nav: true, .. });
        let line = crate::match_rebinding::line_type(&name, self.typer, self.interner);
        let (truthy, falsey) = analysis.edges_or_identity(scope);
        let truthy =
            truthy.with_global("$_", self.typer.narrow_truthy(line, self.interner));
        let falsey = if safe_nav {
            falsey
        } else {
            falsey.with_global("$_", self.typer.narrow_falsey(line, self.interner))
        };
        Analysis::Edges(truthy, falsey)
    }

    /// `LastLine.reads_line?` (`last_line.rb:88`): the call certainly is a
    /// C reader run in this frame. The reference resolves the receiver's
    /// RBS definition owner through `Reflection` and excludes the
    /// delegating `Tempfile`; the port accepts the direct IO family and
    /// declines every other receiver class — a project class with its own
    /// reader is already excluded by the project-defines gate. An
    /// implicit-self `readline` declines as the reference does (#1415: it
    /// never returns falsey).
    fn reads_line(&mut self, reader: NodeId, scope: &Scope) -> Option<String> {
        let Node::Call {
            receiver,
            method,
            block_body,
            block_span,
            ..
        } = self.ast.get(reader)
        else {
            return None;
        };
        let name = method.clone();
        if !matches!(name.as_str(), "gets" | "readline") {
            return None;
        }
        if block_span.is_some() || !block_body.is_empty() {
            return None;
        }
        // `BlockCallTiming.project_defines_anywhere?` + the patched readers:
        // a project redefinition anywhere makes the reader its own Ruby
        // method, which sets its own frame's `$_`.
        if self.typer.source.project_defines_method_name(&name) {
            return None;
        }
        let Some(receiver) = *receiver else {
            return (name == "gets").then_some(name);
        };
        match self.ast.get(receiver) {
            Node::SelfExpr { .. } => (name == "gets").then_some(name),
            // `reader_global?` (last_line.rb:310): `$stdin` and `$<` (ARGF),
            // bound or not.
            Node::VariableRead { name: recv, .. } if recv == "$stdin" || recv == "$<" => {
                Some(name)
            }
            _ => {
                let ty = type_of_in_scope(self.ast, self.typer, receiver, scope, self.interner);
                let class = self.nominal_class_name(ty)?;
                matches!(class.as_str(), "IO" | "File" | "StringIO").then_some(name)
            }
        }
    }

    fn analyse_shape(&mut self, node: NodeId, scope: &Scope) -> Analysis {
        match self.ast.get(node).clone() {
            Node::Statements {
                body,
                kind: StatementsKind::Sequence,
                ..
            } => self.analyse_statements(&body, scope),
            Node::BeginRescue { body, clauses, .. }
                if clauses.is_empty()
                    && (self.ast.is_paren_carrier(node) || self.ast.is_else_carrier(node)) =>
            {
                self.analyse_statements(&body, scope)
            }
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                self.local_truthiness_edges(&name, scope)
            }
            Node::InstanceVariableWrite { name, .. } => self.ivar_truthiness_edges(&name, scope),
            Node::VariableRead { name, .. }
                if name.starts_with('@') && !name.starts_with("@@") =>
            {
                self.ivar_truthiness_edges(&name, scope)
            }
            // A global READ goes through `analyse_slot_read`, whose
            // `narrow_slot` records the pre-guard type. A global WRITE tests
            // the value just stored and uses the plain write transition.
            Node::VariableRead { name, .. } if name.starts_with('$') => {
                self.slot_truthiness_edges(node, scope)
            }
            Node::VariableWrite { name, .. } => self.sigilled_write_truthiness_edges(&name, scope),
            Node::ConstantRead { .. } => self.slot_truthiness_edges(node, scope),
            // `/(?<x>...)/ =~ str` lowers to a `Recovered` carrier holding
            // the wrapped `=~` call, plus an `UnmodeledWrite` marker naming
            // the capture targets (`analyse_match_write`, narrowing.rb:1292).
            // Only the carrier whose span actually carries capture targets
            // takes the match-write reading; every other recovered carrier
            // stays unsupported.
            Node::Statements {
                span,
                kind: StatementsKind::Recovered,
                ..
            } if crate::match_rebinding::match_write_call(self.ast, node).is_some() => {
                self.analyse_match_write(node, span, scope)
            }
            Node::Logical {
                left,
                right,
                is_and,
                ..
            } => {
                if is_and {
                    self.analyse_and(left, right, scope)
                } else {
                    self.analyse_or(left, right, scope)
                }
            }
            Node::If { .. } => self.analyse_conditional(node, scope),
            Node::Call { .. } => self.analyse_call(node, scope),
            _ => Analysis::Unsupported,
        }
    }

    fn analyse_statements(&mut self, body: &[NodeId], scope: &Scope) -> Analysis {
        let Some(&tail) = body.last() else {
            return Analysis::Unsupported;
        };
        self.analyse(tail, scope)
    }

    /// `local_truthiness_edges` (`narrowing.rb:1108`): the truthy edge removes
    /// `nil`/`false`; the falsey edge keeps only them. The optimistic-origin
    /// mark is a side table S11 owns; the evaluator already records that veto.
    fn local_truthiness_edges(&mut self, name: &str, scope: &Scope) -> Analysis {
        let Some(current) = scope.local(name) else {
            return Analysis::Identity;
        };
        let truthy = self.narrow_truthy(current);
        let falsey = self.narrow_falsey(current);
        let mut truthy_scope = scope.with_narrowed_local(name, truthy);
        let mut falsey_scope = scope.with_narrowed_local(name, falsey);
        let prior_bot = scope.has_local_bot_guard(name);
        let prior_widened = scope.class_guard_widened(name);
        let prior_class = scope.class_narrowing(name).map(str::to_string);
        let prior_origins = scope.class_narrowing_origins(name);
        for edge in [&mut truthy_scope, &mut falsey_scope] {
            if prior_bot {
                *edge = edge.with_bot_guard_classes(
                    BotGuardSubject::Local,
                    name,
                    &["NilClass".to_string()],
                );
            } else if prior_widened {
                *edge = edge.with_widened_class_guard(name);
            } else if let Some(prior) = prior_class.as_deref() {
                *edge = edge.restore_class_narrowing_preserved(name, prior, prior_origins);
            }
        }
        Analysis::Edges(truthy_scope, falsey_scope)
    }

    fn ivar_truthiness_edges(&mut self, name: &str, scope: &Scope) -> Analysis {
        let Some(current) = scope.ivar(name) else {
            return Analysis::Identity;
        };
        let truthy = self.narrow_truthy(current);
        let falsey = self.narrow_falsey(current);
        Analysis::Edges(scope.with_ivar(name, truthy), scope.with_ivar(name, falsey))
    }

    fn slot_truthiness_edges(&mut self, node: NodeId, scope: &Scope) -> Analysis {
        let Some(slot) = self.receiver_slot(node, scope, SlotMask::GLOBAL_AND_CONSTANT) else {
            return Analysis::Identity;
        };
        let truthy = self.narrow_truthy(slot.current);
        let falsey = self.narrow_falsey(slot.current);
        Analysis::Edges(
            self.narrow_slot(scope, &slot, truthy, false),
            self.narrow_slot(scope, &slot, falsey, false),
        )
    }

    /// Truthiness of the value a cvar/global write leaves. The reference
    /// deliberately does not include a bare class-variable READ in this
    /// catalogue, and an ivar write shares the ivar reader above.
    fn sigilled_write_truthiness_edges(&mut self, name: &str, scope: &Scope) -> Analysis {
        if name.starts_with("@@") {
            let Some(current) = scope.cvar(name) else {
                return Analysis::Identity;
            };
            let truthy = self.narrow_truthy(current);
            let falsey = self.narrow_falsey(current);
            return Analysis::Edges(scope.with_cvar(name, truthy), scope.with_cvar(name, falsey));
        }
        if name.starts_with('$') {
            let Some(current) = scope.global(name) else {
                return Analysis::Identity;
            };
            let truthy = self.narrow_truthy(current);
            let falsey = self.narrow_falsey(current);
            return Analysis::Edges(
                scope.with_global(name, truthy),
                scope.with_global(name, falsey),
            );
        }
        if name.starts_with('@') {
            return self.ivar_truthiness_edges(name, scope);
        }
        Analysis::Unsupported
    }

    /// `analyse_call` restricted to the S5 catalogue. A built-in predicate's
    /// edges are computed first; for a safe-navigation spelling the non-nil
    /// receiver proof is then layered over the truthy edge, exactly as
    /// `apply_safe_nav_non_nil` does in the reference.
    fn analyse_call(&mut self, node: NodeId, scope: &Scope) -> Analysis {
        let Node::Call {
            receiver: Some(receiver),
            method,
            args,
            block_body,
            block_span,
            safe_nav,
            ..
        } = self.ast.get(node).clone()
        else {
            return Analysis::Unsupported;
        };
        // `node.block` in the reference is presence, not a nonempty body: an
        // empty literal block also makes the receiver's value unknowable.
        if block_span.is_some() || !block_body.is_empty() {
            return Analysis::Identity;
        }

        let recognised_builtin = matches!(
            method.as_str(),
            "nil?" | "!" | "is_a?" | "kind_of?" | "instance_of?" | "==="
        );
        let builtin = match method.as_str() {
            // A safe-navigated `nil?` is not the ordinary nil predicate: a
            // nil receiver skips the call and makes the whole expression
            // falsey, so the falsey edge must keep that nil fragment. The
            // generic safe-navigation proof below is the reference's reading
            // of the direct form; a chained `.nil?` still reaches
            // `analyse_safe_nav_chain`.
            "nil?" if args.is_empty() && !safe_nav => self.analyse_nil_predicate(receiver, scope),
            "!" if args.is_empty() => self.analyse(receiver, scope).reverse(),
            "is_a?" | "kind_of?" => {
                self.analyse_class_predicate(node, receiver, &args, scope, false)
            }
            "instance_of?" => self.analyse_class_predicate(node, receiver, &args, scope, true),
            "===" => self.analyse_case_equality_predicate(node, receiver, &args, scope),
            // `dispatch_regex_match_predicate` (narrowing.rb:1480): the
            // `=~` match edge binds the match-data globals, reversed for
            // `!~`, gated on the receiver (`gated_regex_match_edges`).
            "=~" => self.analyse_regex_match_predicate(node, receiver, &args, safe_nav, scope),
            "!~" => self
                .analyse_regex_match_predicate(node, receiver, &args, safe_nav, scope)
                .reverse(),
            "==" | "!=" => {
                match self.analyse_equality_predicate(receiver, &args, scope, &method) {
                    Analysis::Identity | Analysis::Unsupported => self
                        .analyse_safe_nav_chain_equality(node, receiver, &args, scope, &method)
                        .unwrap_or(Analysis::Unsupported),
                    edges => edges,
                }
            }
            _ => Analysis::Unsupported,
        };
        if matches!(builtin, Analysis::Edges(_, _) | Analysis::PartialEdges(_, _)) {
            return self.apply_safe_nav_non_nil(receiver, scope, builtin, safe_nav);
        }

        // A built-in analyser returning nil is not the end of dispatch: the
        // reference then tries the safe-navigation receiver/chain proofs.
        // `backup&.user.nil?` is the canonical shape — the `nil?` analyser
        // cannot rebind the chain itself, but the truthy chain proof can
        // still narrow the safe-navigation root on the opposite edge.
        if let Some(analysis) = self.analyse_safe_nav_receiver(receiver, scope, safe_nav) {
            return analysis;
        }
        if safe_nav || matches!(self.ast.get(receiver), Node::Call { .. }) {
            if let Some(analysis) = self.analyse_safe_nav_chain(node, scope) {
                return analysis;
            }
        }
        if recognised_builtin {
            Analysis::Identity
        } else {
            Analysis::Unsupported
        }
    }

    // -------------------------------------------------------------------
    // F1 S11b — the regex match edge (`gated_regex_match_edges`,
    // narrowing.rb:1796) and the match-write carrier (:1292)
    // -------------------------------------------------------------------

    /// `analyse_regex_match_predicate` / `analyse_regex_not_match_predicate`
    /// (narrowing.rb:1778/:1788): the `=~` match edge binds the match-data
    /// globals; the caller reverses the pair for `!~`. `None` — the
    /// reference's nil — is the unrecognised shape, which falls through to
    /// the rest of the call catalogue (`Unsupported`).
    fn analyse_regex_match_predicate(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        args: &[NodeId],
        safe_nav: bool,
        scope: &Scope,
    ) -> Analysis {
        let Some((truthy, falsey)) = self.gated_regex_match_edges(node, receiver, args, scope)
        else {
            return Analysis::Unsupported;
        };
        // `match_receiver_edges`'s safe-navigation half (narrowing.rb:1870):
        // `recv&.=~` answers nil without matching on a nil receiver, so the
        // match edge is the only one kept.
        let _ = safe_nav;
        Analysis::Edges(truthy, falsey)
    }

    /// `gated_regex_match_edges` (narrowing.rb:1796): the ungated edges of a
    /// recognised match, then the receiver's gate — `:both` keeps the pair,
    /// `:match` keeps only the match edge with the no-match edge forgotten,
    /// and no gate at all leaves both edges forgotten (the match rebinds the
    /// globals whatever its own outcome proved).
    fn gated_regex_match_edges(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        args: &[NodeId],
        scope: &Scope,
    ) -> Option<(Scope, Scope)> {
        let analysis = self.regex_match_groups(node, receiver, args)?;
        let required = crate::regex_groups::required_indices(analysis.as_ref());
        let (match_edge, no_match) =
            self.regex_match_predicate_scopes(scope, &required, analysis.as_ref());
        let forgotten = scope.forget_match_globals();
        match self.match_receiver_gate(node, receiver, scope) {
            MatchEdges::Both => Some((match_edge, no_match)),
            MatchEdges::Match => Some((match_edge, forgotten)),
            MatchEdges::None => Some((forgotten.clone(), forgotten)),
        }
    }

    /// `regex_match_edges`' pattern half (narrowing.rb:1822): exactly one
    /// operand resolves to a countable regex pattern. The port reads
    /// literal patterns only — the reference's `Constant[Regexp]` operand
    /// pin (`regex_operand_from_constant`, narrowing.rb:2031) has no lowered
    /// equivalent, so a constant operand declines the edge (coverage only,
    /// never an invention). `//x` is read through `RegexGroups::analyze`,
    /// which drops extended-mode whitespace and comments.
    fn regex_match_groups(
        &self,
        _node: NodeId,
        receiver: NodeId,
        args: &[NodeId],
    ) -> Option<Option<crate::regex_groups::Analysis>> {
        let [arg] = args else {
            return None;
        };
        let (source, extended) = match (self.ast.get(receiver), self.ast.get(*arg)) {
            (Node::RegexpLit { .. }, Node::RegexpLit { .. }) => return None,
            (Node::RegexpLit { source, extended, .. }, _)
            | (_, Node::RegexpLit { source, extended, .. }) => (source, *extended),
            _ => return None,
        };
        Some(crate::regex_groups::analyze(source, extended))
    }

    /// `regex_match_predicate_scopes` (narrowing.rb:2063): both edges start
    /// from the entry with the match globals forgotten (the match rebinds
    /// every one of them), then the truthy edge binds `$~` to a `MatchData`
    /// and `$&`/`` $` ``/`$'` to a `String`, the falsey edge binds each to
    /// `nil`, and the unconditional numbered groups and `$+` follow the same
    /// pair (an optional or alternation-reachable group stays unbound: Ruby
    /// reads `nil` for it even on a successful match). A group inside a
    /// negative lookaround reads `nil` on the match edge, and each group
    /// index/name of a pattern the walk counted gets a `$~[key]` slot (and
    /// `$~()` the count) for `MatchData#[]` folding.
    fn regex_match_predicate_scopes(
        &mut self,
        scope: &Scope,
        unconditional: &std::collections::BTreeSet<usize>,
        analysis: Option<&crate::regex_groups::Analysis>,
    ) -> (Scope, Scope) {
        let match_data = self.nominal_or_untyped("MatchData");
        let string = self.nominal_or_untyped("String");
        let nil = self.interner.nil();
        let mut truthy = scope.forget_match_globals();
        let mut falsey = truthy.clone();
        truthy = truthy.with_global("$~", match_data);
        falsey = falsey.with_global("$~", nil);
        truthy = self.bind_group_slots(truthy, analysis);
        for name in ["$&", "$`", "$'"] {
            truthy = truthy.with_global(name, string);
            falsey = falsey.with_global(name, nil);
        }
        for &index in unconditional {
            let name = format!("${index}");
            truthy = truthy.with_global(&name, string);
            falsey = falsey.with_global(&name, nil);
        }
        for index in crate::regex_groups::never_indices(analysis) {
            truthy = truthy.with_global(&format!("${index}"), nil);
        }
        // `$+` is the LAST matched group: nil on a success whose groups are
        // all optional or absent, so it narrows only when some group is
        // guaranteed to participate (#177) — the same gate `$N` uses.
        if !unconditional.is_empty() {
            truthy = truthy.with_global("$+", string);
            falsey = falsey.with_global("$+", nil);
        }
        (truthy, falsey)
    }

    /// `bind_group_slots` (regex_match.rb:385): the match edge records how
    /// many groups the pattern numbers in `$~()` and each group index/name's
    /// status in its `$~[key]` slot — `String` for a group every match sets,
    /// `nil` for one no match ever sets (inside a negative lookaround), and
    /// `String | nil` for one a match may leave unset.
    fn bind_group_slots(
        &mut self,
        scope: Scope,
        analysis: Option<&crate::regex_groups::Analysis>,
    ) -> Scope {
        let Some(analysis) = analysis else {
            return scope;
        };
        let Some(count) = analysis.count else {
            return scope;
        };
        let string = self.nominal_or_untyped("String");
        let nil = self.interner.nil();
        let maybe = rigor_types::Algebra::union(self.interner, &[string, nil]);
        let mut scope = scope.with_global(
            "$~()",
            self.interner.intern(Type::Constant(Scalar::Int(count as i64))),
        );
        for (key, status) in &analysis.statuses {
            let ty = match status {
                crate::regex_groups::Status::Required => string,
                crate::regex_groups::Status::Never => nil,
                crate::regex_groups::Status::Optional => maybe,
            };
            scope = scope.with_global(&Self::group_slot(key), ty);
        }
        scope
    }

    /// `match_receiver_edges` (narrowing.rb:1860): which edges of
    /// `recv =~ pattern` / `recv !~ pattern` the receiver lets the analysis
    /// narrow. A regexp-pattern receiver runs `Regexp#=~`, which sets `$~`
    /// on both outcomes; `String`/`Symbol` members do the same; `NilClass`
    /// answers nil without touching `$~`, so it never reaches the match
    /// edge; a `Dynamic` receiver may be nil at run time; a safe-navigated
    /// call answers nil without matching on a nil receiver.
    fn match_receiver_gate(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        scope: &Scope,
    ) -> MatchEdges {
        let is_not_match = matches!(self.ast.get(node), Node::Call { method, .. } if method == "!~");
        let safe_nav = matches!(self.ast.get(node), Node::Call { safe_nav: true, .. });
        // A pattern receiver keeps both edges.
        if matches!(self.ast.get(receiver), Node::RegexpLit { .. }) {
            return if safe_nav && is_not_match {
                MatchEdges::None
            } else {
                MatchEdges::Both
            };
        }
        let ty = type_of_in_scope(self.ast, self.typer, receiver, scope, self.interner);
        let kinds = self.match_member_kinds(ty);
        let edges = if is_not_match {
            not_match_operator_edges(&kinds)
        } else {
            match_operator_edges(&kinds)
        };
        match edges {
            Some(MatchEdges::Both) if safe_nav => MatchEdges::Match,
            other => other.unwrap_or(MatchEdges::None),
        }
    }

    /// `match_member_kinds` (narrowing.rb:1911) over the port's lattice. The
    /// reference's `:string_subclass` (a project class below String) and
    /// `:custom` (a project-defined `=~`) members read project ancestry the
    /// port does not resolve here; unclassifiable members read as the
    /// reference's nil kind — `:match` for `=~` and no edge for `!~` — the
    /// decline side on both.
    fn match_member_kinds(&mut self, ty: TypeId) -> Vec<MatchKind> {
        match self.interner.get(ty) {
            Type::Union(members) => {
                let members = members.clone();
                members.iter().flat_map(|&m| self.match_member_kinds(m)).collect()
            }
            // `match_dynamic_kind` (narrowing.rb:1931): untyped, or a facet
            // whose members are all Strings, Symbols and nil.
            Type::Dynamic(facet) => {
                if matches!(self.interner.get(*facet), Type::Top) {
                    return vec![MatchKind::Dynamic];
                }
                let facet = *facet;
                let kinds = self.match_member_kinds(facet);
                if kinds.iter().all(|kind| {
                    STRING_MATCH_KINDS.contains(kind)
                        || matches!(kind, MatchKind::Nil | MatchKind::Dynamic)
                }) {
                    vec![MatchKind::Dynamic]
                } else {
                    vec![MatchKind::Other]
                }
            }
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => vec![MatchKind::String],
            Type::Constant(Scalar::Sym(_)) => vec![MatchKind::Symbol],
            Type::Constant(Scalar::Nil) => vec![MatchKind::Nil],
            Type::Nominal { .. } => match self.nominal_class_name(ty) {
                Some(name) => match name.as_str() {
                    "String" => vec![MatchKind::String],
                    "Symbol" => vec![MatchKind::Symbol],
                    "NilClass" => vec![MatchKind::Nil],
                    _ => vec![MatchKind::Other],
                },
                None => vec![MatchKind::Other],
            },
            _ => vec![MatchKind::Other],
        }
    }

    /// `analyse_match_write` (narrowing.rb:1292): the wrapped `=~` of a
    /// `MatchWriteNode` — each named-capture target is `String` (or its
    /// refinement), `nil` where no match ever sets it (inside a negative
    /// lookaround), and the set-or-nil union where a match may leave it
    /// unset or the walk leaves it unstatused; the falsey edge binds every
    /// capture to `nil`. Both edges forget the match globals (the match
    /// rebinds them and this rule binds none, #1482). The reference's curated
    /// capture-body refinements (`match_write_capture_refinements`, :1314)
    /// are part B; the `String` baseline stands here.
    fn analyse_match_write(
        &mut self,
        node: NodeId,
        span: rigor_parse::Span,
        scope: &Scope,
    ) -> Analysis {
        let targets = crate::match_rebinding::unmodeled_write_names_in(self.ast, span);
        let statuses = self.match_write_name_status(node, &targets);
        let string = self.nominal_or_untyped("String");
        let nil = self.interner.nil();
        let maybe = rigor_types::Algebra::union(self.interner, &[string, nil]);
        let mut truthy = scope.forget_match_globals();
        let mut falsey = truthy.clone();
        for name in targets {
            let ty = match statuses.get(&name) {
                Some(crate::regex_groups::Status::Never) => nil,
                Some(crate::regex_groups::Status::Optional) => maybe,
                _ => string,
            };
            truthy = truthy.with_local(&name, ty);
            falsey = falsey.with_local(&name, nil);
        }
        Analysis::Edges(truthy, falsey)
    }

    /// `match_write_name_status` (narrowing.rb:1096): the group status of
    /// each named capture in the `MatchWriteNode`'s pattern, for names the
    /// walk can status. A name the pattern carries but the walk leaves
    /// unstatused reads `:optional` unless the pattern carries a
    /// back-reference (#4058); an unreadable pattern returns empty and keeps
    /// the `String` baseline.
    fn match_write_name_status(
        &self,
        node: NodeId,
        targets: &[String],
    ) -> std::collections::HashMap<String, crate::regex_groups::Status> {
        let Some(call) = crate::match_rebinding::match_write_call(self.ast, node) else {
            return std::collections::HashMap::new();
        };
        let Some((source, extended)) = (match self.ast.get(call) {
            Node::Call { receiver: Some(receiver), .. } => match self.ast.get(*receiver) {
                Node::RegexpLit { source, extended, .. } => Some((source.as_str(), *extended)),
                _ => None,
            },
            _ => None,
        }) else {
            return std::collections::HashMap::new();
        };
        let Some(analysis) = crate::regex_groups::analyze(source, extended) else {
            return std::collections::HashMap::new();
        };
        let mut statused: std::collections::HashMap<String, crate::regex_groups::Status> =
            analysis
                .statuses
                .iter()
                .filter_map(|(key, status)| match key {
                    crate::regex_groups::GroupKey::Name(name) => Some((name.clone(), *status)),
                    _ => None,
                })
                .collect();
        if !crate::regex_groups::backreference(source, extended) {
            for name in targets {
                statused
                    .entry(name.clone())
                    .or_insert(crate::regex_groups::Status::Optional);
            }
        }
        statused
    }

    /// `RegexMatch.group_slot` (regex_match.rb:413): the match-frame slot
    /// that records whether a match sets the group `key`, an Integer index
    /// or a name, read by `$~[key]` and `Regexp.last_match(:name)`.
    fn group_slot(key: &crate::regex_groups::GroupKey) -> String {
        match key {
            crate::regex_groups::GroupKey::Index(index) => format!("$~[{index}]"),
            crate::regex_groups::GroupKey::Name(name) => format!("$~[{name}]"),
        }
    }

    /// `x == lit` / `x != lit` on a bare local against a trusted literal
    /// (`analyse_equality_predicate`, narrowing.rb:2340). The peer must be a
    /// literal NODE — `equality_local_literal` reads no other shape, so a
    /// pinned-local peer narrows nothing — and Float literals are excluded
    /// from `static_literal_type` outright (`1.0 == 1` is true in Ruby, so
    /// trusting the pinned value would mis-narrow). The reference also
    /// records an equality FACT for relational reasoning across later
    /// predicates; the port has no fact store yet, so only the scope edges
    /// are ported — the facts never change these two scopes themselves.
    fn analyse_equality_predicate(
        &mut self,
        receiver: NodeId,
        args: &[NodeId],
        scope: &Scope,
        equality: &str,
    ) -> Analysis {
        if args.len() != 1 {
            return Analysis::Identity;
        }
        if self.ast.paren_unwrapped(receiver) || self.ast.paren_unwrapped(args[0]) {
            return Analysis::Identity;
        }
        let Some((name, literal)) = self.equality_local_literal(receiver, args[0]) else {
            return Analysis::Identity;
        };
        let Some(current) = scope.local(&name) else {
            return Analysis::Identity;
        };
        let positive = self.narrow_equal(current, &literal);
        let negative = self.narrow_not_equal(current, &literal);
        let (truthy, falsey) = if equality == "==" {
            (positive, negative)
        } else {
            (negative, positive)
        };
        let mut truthy_scope = scope.with_narrowed_local(&name, truthy);
        let mut falsey_scope = scope.with_narrowed_local(&name, falsey);
        let nil_literal = matches!(literal, Scalar::Nil);
        if nil_literal {
            if equality == "==" {
                truthy_scope = truthy_scope.with_class_assertion(&name, "NilClass");
                if matches!(self.interner.get(truthy), Type::Bottom) {
                    truthy_scope = truthy_scope.with_bot_guard_classes(
                        BotGuardSubject::Local,
                        &name,
                        &["NilClass".to_string()],
                    );
                }
            } else {
                falsey_scope = falsey_scope.with_class_assertion(&name, "NilClass");
                if matches!(self.interner.get(falsey), Type::Bottom) {
                    falsey_scope = falsey_scope.with_bot_guard_classes(
                        BotGuardSubject::Local,
                        &name,
                        &["NilClass".to_string()],
                    );
                }
            }
        }
        let restore_truthy = !nil_literal || equality == "!=";
        let restore_falsey = !nil_literal || equality == "==";
        let prior_bot = scope.has_local_bot_guard(&name);
        let prior_widened = scope.class_guard_widened(&name);
        let prior_class = scope.class_narrowing(&name).map(str::to_string);
        let prior_origins = scope.class_narrowing_origins(&name);
        for (edge, restore) in [
            (&mut truthy_scope, restore_truthy),
            (&mut falsey_scope, restore_falsey),
        ] {
            if !restore {
                continue;
            }
            if prior_bot {
                *edge = edge.with_bot_guard_classes(
                    BotGuardSubject::Local,
                    &name,
                    &["NilClass".to_string()],
                );
            } else if prior_widened {
                *edge = edge.with_widened_class_guard(&name);
            } else if let Some(prior) = prior_class.as_deref() {
                *edge = edge.restore_class_narrowing_preserved(&name, prior, prior_origins);
            }
        }
        Analysis::Edges(truthy_scope, falsey_scope)
    }

    /// `(local name, literal)` for `local == lit` or `lit == local`
    /// (`equality_local_literal`, narrowing.rb:2551).
    fn equality_local_literal(&mut self, left: NodeId, right: NodeId) -> Option<(String, Scalar)> {
        if let Node::LocalVariableRead { name, .. } = self.ast.get(left) {
            if let Some(literal) = self.static_literal_scalar(right) {
                return Some((name.clone(), literal));
            }
        }
        let Node::LocalVariableRead { name, .. } = self.ast.get(right) else {
            return None;
        };
        let literal = self.static_literal_scalar(left)?;
        Some((name.clone(), literal))
    }

    /// The literal node shapes `static_literal_type` reads
    /// (narrowing.rb:2560): Integer/String/Symbol/true/false/nil literal
    /// nodes — never a Float, never anything `scope.type_of` would have to
    /// compute. Every class in the trusted list is covered by construction,
    /// so no separate `trusted_equality_literal?` check is needed.
    fn static_literal_scalar(&mut self, node: NodeId) -> Option<Scalar> {
        match self.ast.get(node) {
            Node::IntegerLit { .. }
            | Node::StringLit { .. }
            | Node::SymbolLit { .. }
            | Node::TrueLit { .. }
            | Node::FalseLit { .. }
            | Node::NilLit { .. } => crate::reach::literal_scalar(self.ast, node),
            _ => None,
        }
    }

    /// `narrow_equal` (narrowing.rb:207): singleton literals narrow any
    /// carrier memberwise; other trusted literals narrow only an already
    /// finite trusted-literal domain.
    fn narrow_equal(&mut self, ty: TypeId, literal: &Scalar) -> TypeId {
        if matches!(literal, Scalar::Nil | Scalar::Bool(_)) {
            self.narrow_singleton_equal(ty, literal, true)
        } else if self.finite_trusted_literal_domain(ty) {
            self.narrow_finite_equal(ty, literal, true)
        } else {
            ty
        }
    }

    /// `narrow_not_equal` (narrowing.rb:222).
    fn narrow_not_equal(&mut self, ty: TypeId, literal: &Scalar) -> TypeId {
        if matches!(literal, Scalar::Nil | Scalar::Bool(_)) {
            self.narrow_singleton_equal(ty, literal, false)
        } else if self.finite_trusted_literal_domain(ty) {
            self.narrow_finite_equal(ty, literal, false)
        } else {
            ty
        }
    }

    /// `finite_trusted_literal_domain?` (narrowing.rb:1029): Bot, a trusted
    /// Constant, or a union whose members all qualify. (Float Constants are
    /// not trusted equality literals, so they break the domain.)
    fn finite_trusted_literal_domain(&mut self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Bottom => true,
            Type::Constant(scalar) => !matches!(scalar, Scalar::Float(_)),
            Type::Union(members) => {
                let members = members.clone();
                members
                    .iter()
                    .all(|&member| self.finite_trusted_literal_domain(member))
            }
            _ => false,
        }
    }

    /// `narrow_finite_equal` / `narrow_finite_not_equal` (narrowing.rb:1040):
    /// memberwise literal equality over a finite domain. The `eq` flag is
    /// the polarity: positive keeps the equal members, negative drops them.
    fn narrow_finite_equal(&mut self, ty: TypeId, literal: &Scalar, eq: bool) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Bottom => ty,
            Type::Constant(scalar) => {
                if (scalar == *literal) == eq {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_finite_equal(member, literal, eq))
                    .collect();
                self.union_members(narrowed)
            }
            _ => {
                if eq {
                    self.interner.bottom()
                } else {
                    ty
                }
            }
        }
    }

    /// `narrow_singleton_equal` / `narrow_singleton_not_equal`
    /// (narrowing.rb:1054,1071): nil/true/false narrow memberwise over any
    /// carrier — a Nominal keeps iff its class is the singleton's
    /// (`singleton_nominal_matches?`), shapes and class objects drop on the
    /// positive edge (`narrow_singleton_equal_other`), and everything else
    /// flows through unchanged.
    fn narrow_singleton_equal(&mut self, ty: TypeId, literal: &Scalar, eq: bool) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(scalar) => {
                if (scalar == *literal) == eq {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::Nominal { .. } => {
                let matches = self.singleton_nominal_matches(ty, literal);
                if matches == eq {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_singleton_equal(member, literal, eq))
                    .collect();
                self.union_members(narrowed)
            }
            Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => {
                if eq {
                    self.interner.bottom()
                } else {
                    ty
                }
            }
            _ => ty,
        }
    }

    /// `singleton_nominal_matches?` (narrowing.rb:1084).
    fn singleton_nominal_matches(&mut self, ty: TypeId, literal: &Scalar) -> bool {
        let expected = match literal {
            Scalar::Nil => "NilClass",
            Scalar::Bool(true) => "TrueClass",
            Scalar::Bool(false) => "FalseClass",
            _ => return false,
        };
        self.nominal_class_name(ty).as_deref() == Some(expected)
    }

    /// `x.nil?` on any receiver slot (`analyse_nil_predicate`, narrowing.rb:3677).
    fn analyse_nil_predicate(&mut self, receiver: NodeId, scope: &Scope) -> Analysis {
        let Some(slot) = self.predicate_receiver_slot(receiver, scope, SlotMask::ALL) else {
            return Analysis::Identity;
        };
        let prior_bot = slot.kind == SlotKind::Local && scope.has_local_bot_guard(&slot.name);
        let prior_widened =
            slot.kind == SlotKind::Local && scope.class_guard_widened(&slot.name);
        let prior_class = (slot.kind == SlotKind::Local)
            .then(|| scope.class_narrowing(&slot.name).map(str::to_string))
            .flatten();
        let prior_origins = (slot.kind == SlotKind::Local)
            .then(|| scope.class_narrowing_origins(&slot.name).cloned())
            .flatten();
        let nil = self.narrow_nil(slot.current);
        let non_nil = self.narrow_non_nil(slot.current);
        let mut truthy = self.narrow_slot(scope, &slot, nil, false);
        truthy = self.record_bot_guard(truthy, &slot, nil, &["NilClass".to_string()]);
        if slot.kind == SlotKind::Local {
            truthy = truthy.with_class_assertion(&slot.name, "NilClass");
        }
        let mut falsey = self.narrow_slot(scope, &slot, non_nil, false);
        if slot.kind == SlotKind::Local {
            let class_names = ["NilClass".to_string()];
            if prior_bot {
                falsey = falsey
                    .with_bot_guard_classes(BotGuardSubject::Local, &slot.name, &class_names);
            } else if prior_widened {
                falsey = falsey.with_widened_class_guard(&slot.name);
            } else if let Some(prior) = prior_class {
                falsey = falsey.restore_class_narrowing_preserved(
                    &slot.name,
                    &prior,
                    prior_origins.as_ref(),
                );
            }
        }
        Analysis::Edges(truthy, falsey.without_class_assertions())
    }

    /// `recv.is_a?(C)` / `kind_of?` / `instance_of?` (`analyse_class_predicate`,
    /// narrowing.rb:2609). Local receivers rebind the local; global/constant
    /// and ivar receivers use their guarded side tables; stable one-hop chains
    /// write the chain-narrowing table.
    fn analyse_class_predicate(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        args: &[NodeId],
        scope: &Scope,
        exact: bool,
    ) -> Analysis {
        if args.len() != 1 || self.parenthesized_read(receiver) {
            return Analysis::Identity;
        }
        let Some(class_name) = self.rooted_class_predicate_name(args[0], node) else {
            return Analysis::Identity;
        };
        let mintable = self
            .typer
            .guard_constant(self.ast, args[0], self.ast.get(node).span())
            .is_some_and(|(_, mintable)| mintable);
        match self.ast.get(receiver) {
            Node::LocalVariableRead { name, .. }
            | Node::LocalVariableWrite { name, .. }
            | Node::LocalVariableOpWrite { name, .. } => {
                let name = name.clone();
                let Some(current) = scope.local(&name) else {
                    return Analysis::Identity;
                };
                let slot = ReceiverSlot {
                    kind: SlotKind::Local,
                    name,
                    current,
                };
                let legacy_guard = matches!(self.ast.get(receiver), Node::LocalVariableRead { .. })
                    && !self.ast.paren_unwrapped(receiver);
                self.class_slot_scopes(
                    scope,
                    &slot,
                    &class_name,
                    exact,
                    mintable,
                    node,
                    legacy_guard,
                )
            }
            Node::Call { .. } => {
                let Some((kind, receiver_name, method_name)) = self.stable_chain_address(receiver)
                else {
                    return Analysis::Identity;
                };
                let legacy_chain = kind == ChainReceiverKind::Local
                    && matches!(
                        self.ast.get(receiver),
                        Node::Call {
                            receiver: Some(root),
                            args,
                            block_body,
                            safe_nav: false,
                            ..
                        } if args.is_empty()
                            && block_body.is_empty()
                            && !self.ast.paren_unwrapped(*root)
                    );
                let current = self.type_of_node(receiver, scope);
                if legacy_chain {
                    let prior = scope
                        .chain_class_narrowing(kind, &receiver_name, &method_name)
                        .map(str::to_string);
                    let truthy_scope = if matches!(self.interner.get(current), Type::Bottom) {
                        scope.with_method_chain_narrowing(
                            kind,
                            &receiver_name,
                            &method_name,
                            current,
                        )
                    } else if let Some(prior) = prior {
                        match self.legacy_meet_narrowed(&prior, &class_name, exact) {
                            Some(LegacyGuardFact::Narrowed(class)) => {
                                let ty = self.narrow_class(current, &class, false);
                                scope
                                    .with_method_chain_narrowing(
                                        kind,
                                        &receiver_name,
                                        &method_name,
                                        ty,
                                    )
                                    .with_chain_class_narrowing(
                                        kind,
                                        &receiver_name,
                                        &method_name,
                                        &class,
                                    )
                            }
                            Some(LegacyGuardFact::Bot) => scope
                                .with_method_chain_narrowing(
                                    kind,
                                    &receiver_name,
                                    &method_name,
                                    self.interner.bottom(),
                                )
                                .without_chain_class_narrowing(
                                    kind,
                                    &receiver_name,
                                    &method_name,
                                ),
                            Some(LegacyGuardFact::Widened) => scope
                                .with_method_chain_narrowing(
                                    kind,
                                    &receiver_name,
                                    &method_name,
                                    self.interner.untyped(),
                                )
                                .without_chain_class_narrowing(
                                    kind,
                                    &receiver_name,
                                    &method_name,
                                ),
                            None => scope.clone(),
                        }
                    } else if mintable
                        && matches!(self.interner.get(current), Type::Dynamic(_) | Type::Top)
                    {
                        let ty = self.narrow_class(current, &class_name, exact);
                        scope
                            .with_method_chain_narrowing(
                                kind,
                                &receiver_name,
                                &method_name,
                                ty,
                            )
                            .with_chain_class_narrowing(
                                kind,
                                &receiver_name,
                                &method_name,
                                &class_name,
                            )
                            .with_chain_class_narrowing_origin(
                                kind,
                                &receiver_name,
                                &method_name,
                                node,
                            )
                    } else if !mintable {
                        scope.clone()
                    } else {
                        let ty = self.narrow_class(current, &class_name, exact);
                        scope.with_method_chain_narrowing(
                            kind,
                            &receiver_name,
                            &method_name,
                            ty,
                        )
                    };
                    let falsey = if matches!(self.interner.get(current), Type::Bottom) {
                        current
                    } else {
                        self.narrow_not_class(current, &class_name, exact)
                    };
                    let truthy_scope = truthy_scope.with_chain_class_guard(
                        kind,
                        &receiver_name,
                        &method_name,
                        node,
                    );
                    let falsey_scope = scope.with_method_chain_narrowing(
                        kind,
                        &receiver_name,
                        &method_name,
                        falsey,
                    );
                    return Analysis::Edges(truthy_scope, falsey_scope);
                }
                if !mintable {
                    return Analysis::Edges(scope.clone(), scope.clone());
                }
                let truthy = self.narrow_class(current, &class_name, exact);
                let falsey = self.narrow_not_class(current, &class_name, exact);
                Analysis::Edges(
                    scope.with_method_chain_narrowing(kind, &receiver_name, &method_name, truthy),
                    scope.with_method_chain_narrowing(kind, &receiver_name, &method_name, falsey),
                )
            }
            _ => {
                let Some(slot) = self.predicate_receiver_slot(receiver, scope, SlotMask::CLASS_GUARD) else {
                    return Analysis::Identity;
                };
                let legacy_guard = matches!(self.ast.get(receiver), Node::LocalVariableRead { .. })
                    && !self.ast.paren_unwrapped(receiver);
                self.class_slot_scopes(
                    scope,
                    &slot,
                    &class_name,
                    exact,
                    mintable,
                    node,
                    legacy_guard,
                )
            }
        }
    }

    fn legacy_class_guard_target(&self, node: NodeId) -> Option<LegacyClassGuardTarget> {
        let Node::Call {
            receiver: Some(receiver),
            method,
            args,
            block_body,
            block_span,
            safe_nav,
            span,
            ..
        } = self.ast.get(node)
        else {
            return None;
        };
        let exact = match method.as_str() {
            "is_a?" | "kind_of?" => false,
            "instance_of?" => true,
            _ => return None,
        };
        if *safe_nav || block_span.is_some() || !block_body.is_empty() || args.len() != 1 {
            return None;
        }
        let (class, mintable) = self.typer.guard_constant(self.ast, args[0], *span)?;
        match self.ast.get(*receiver) {
            Node::LocalVariableRead { name, .. } if !self.ast.paren_unwrapped(*receiver) => {
                Some(LegacyClassGuardTarget::Local {
                    name: name.clone(),
                    class,
                    exact,
                    mintable,
                })
            }
            _ => {
                let (kind, root, method_name) = self.stable_chain_address(*receiver)?;
                if kind != ChainReceiverKind::Local {
                    return None;
                }
                let Node::Call {
                    receiver: Some(root_node),
                    args,
                    block_body,
                    block_span,
                    safe_nav,
                    ..
                } = self.ast.get(*receiver)
                else {
                    return None;
                };
                if *safe_nav
                    || block_span.is_some()
                    || !block_body.is_empty()
                    || !args.is_empty()
                    || self.ast.paren_unwrapped(*root_node)
                {
                    return None;
                }
                Some(LegacyClassGuardTarget::Chain {
                    root,
                    method: method_name,
                    class,
                    exact,
                    mintable,
                })
            }
        }
    }

    fn legacy_or_class_guard_edges(
        &mut self,
        left: NodeId,
        right: NodeId,
        entry: &Scope,
        truthy: Scope,
        falsey: Scope,
    ) -> Analysis {
        let (Some(a), Some(b)) = (
            self.legacy_class_guard_target(left),
            self.legacy_class_guard_target(right),
        ) else {
            return Analysis::Edges(truthy, falsey);
        };
        match (a, b) {
            (
                LegacyClassGuardTarget::Local {
                    name,
                    class: ca,
                    exact: ea,
                    mintable: ma,
                },
                LegacyClassGuardTarget::Local {
                    name: nb,
                    class: cb,
                    exact: eb,
                    mintable: mb,
                },
            ) if name == nb && ea == eb => {
                let mut classes = vec![ca];
                if !classes.contains(&cb) {
                    classes.push(cb);
                }
                let exact = ea;
                let mintable = ma && mb && classes.len() == 1;
                let prior = entry.class_narrowing(&name).map(str::to_string);
                let prior_origins = entry.class_narrowing_origins(&name).cloned();
                let mut truthy = truthy.without_local_class_fact(&name);
                if let Some(prior) = prior {
                    let mut survivors: Vec<String> = Vec::new();
                    let mut widened = false;
                    for class in &classes {
                        match self.legacy_meet_narrowed(&prior, class, exact) {
                            Some(LegacyGuardFact::Widened) => widened = true,
                            Some(LegacyGuardFact::Bot) => {}
                            Some(LegacyGuardFact::Narrowed(c)) => {
                                if !survivors.contains(&c) {
                                    survivors.push(c);
                                }
                            }
                            None => {}
                        }
                    }
                    match (widened, survivors.as_slice()) {
                        (true, _) => {
                            truthy = truthy.with_widened_class_guard(&name);
                        }
                        (false, []) => {
                            truthy = truthy.with_bot_guard_classes(
                                BotGuardSubject::Local,
                                &name,
                                &classes,
                            );
                        }
                        (false, [one]) => {
                            truthy = truthy.restore_class_narrowing_preserved(
                                &name,
                                one,
                                prior_origins.as_ref(),
                            );
                        }
                        (false, _) => {}
                    }
                } else {
                    let current = entry.local(&name).unwrap_or(self.interner.untyped());
                    let is_dynamic = matches!(
                        self.interner.get(current),
                        Type::Dynamic(_) | Type::Top
                    );
                    if mintable && classes.len() == 1 && is_dynamic {
                        let class = classes[0].clone();
                        truthy = truthy.restore_class_narrowing(
                            &name,
                            &class,
                            left,
                            prior_origins.as_ref(),
                        );
                    } else if let Some(fact) = if is_dynamic {
                        None
                    } else {
                        self.legacy_precise_union_meet(current, &classes, exact)
                    } {
                        match fact {
                            LegacyGuardFact::Widened => {
                                truthy = truthy.with_widened_class_guard(&name);
                            }
                            LegacyGuardFact::Bot => {
                                truthy = truthy.with_bot_guard_classes(
                                    BotGuardSubject::Local,
                                    &name,
                                    &classes,
                                );
                            }
                            LegacyGuardFact::Narrowed(c) => {
                                if mintable {
                                    truthy = truthy.restore_class_narrowing_preserved(
                                        &name,
                                        &c,
                                        prior_origins.as_ref(),
                                    );
                                }
                            }
                        }
                    }
                }
                Analysis::Edges(truthy.without_class_assertions(), falsey.without_class_assertions())
            }
            (
                LegacyClassGuardTarget::Chain {
                    root,
                    method,
                    class: ca,
                    exact: ea,
                    mintable: ma,
                },
                LegacyClassGuardTarget::Chain {
                    root: rb,
                    method: mb,
                    class: cb,
                    exact: eb,
                    mintable: m_b,
                },
            ) if root == rb && method == mb && ea == eb => {
                let mut classes = vec![ca];
                if !classes.contains(&cb) {
                    classes.push(cb);
                }
                let exact = ea;
                let mintable = ma && m_b && classes.len() == 1;
                let prior = entry
                    .chain_class_narrowing(ChainReceiverKind::Local, &root, &method)
                    .map(str::to_string);
                let prior_origin =
                    entry.chain_class_origin(ChainReceiverKind::Local, &root, &method);
                let mut truthy = truthy.without_chain_class_narrowing(
                    ChainReceiverKind::Local,
                    &root,
                    &method,
                );
                if let Some(prior) = prior {
                    let mut survivors: Vec<String> = Vec::new();
                    let mut widened = false;
                    for class in &classes {
                        match self.legacy_meet_narrowed(&prior, class, exact) {
                            Some(LegacyGuardFact::Widened) => widened = true,
                            Some(LegacyGuardFact::Bot) => {}
                            Some(LegacyGuardFact::Narrowed(c)) => {
                                if !survivors.contains(&c) {
                                    survivors.push(c);
                                }
                            }
                            None => {}
                        }
                    }
                    match (widened, survivors.as_slice()) {
                        (true, _) => {
                            truthy = truthy
                                .with_method_chain_narrowing(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                    self.interner.untyped(),
                                )
                                .without_chain_class_narrowing(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                );
                        }
                        (false, []) => {
                            truthy = truthy
                                .with_method_chain_narrowing(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                    self.interner.bottom(),
                                )
                                .without_chain_class_narrowing(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                );
                        }
                        (false, [one]) => {
                            let ty = self.nominal_or_untyped(one);
                            truthy = truthy
                                .with_method_chain_narrowing(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                    ty,
                                )
                                .with_chain_class_narrowing(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                    one,
                                );
                            if let Some(origin) = prior_origin {
                                truthy = truthy.with_chain_class_narrowing_origin(
                                    ChainReceiverKind::Local,
                                    &root,
                                    &method,
                                    origin,
                                );
                            }
                        }
                        (false, _) => {}
                    }
                } else if mintable {
                    if let Some(class) = classes.first() {
                        let ty = self.nominal_or_untyped(class);
                        truthy = truthy
                            .with_method_chain_narrowing(
                                ChainReceiverKind::Local,
                                &root,
                                &method,
                                ty,
                            )
                            .with_chain_class_narrowing(
                                ChainReceiverKind::Local,
                                &root,
                                &method,
                                class,
                            )
                            .with_chain_class_narrowing_origin(
                                ChainReceiverKind::Local,
                                &root,
                                &method,
                                left,
                            );
                    }
                }
                Analysis::Edges(truthy.without_class_assertions(), falsey.without_class_assertions())
            }
            _ => Analysis::Edges(truthy, falsey),
        }
    }

    fn legacy_precise_union_meet(
        &self,
        current: TypeId,
        classes: &[String],
        exact: bool,
    ) -> Option<LegacyGuardFact> {
        let mut survivors: Vec<String> = Vec::new();
        let mut widened = false;
        let mut met_any = false;
        for class in classes {
            match self.legacy_guard_meet(current, class, exact) {
                LegacyGuardMeet::Keep => {
                    met_any = true;
                }
                LegacyGuardMeet::Bot => {
                    met_any = true;
                }
                LegacyGuardMeet::Widened => {
                    met_any = true;
                    widened = true;
                }
            }
            if let Some(carrier) = self.typer.index.class_name_of(self.interner, current) {
                match self.legacy_meet_narrowed(carrier, class, exact) {
                    Some(LegacyGuardFact::Narrowed(c)) => {
                        if !survivors.contains(&c) {
                            survivors.push(c);
                        }
                    }
                    Some(LegacyGuardFact::Widened) => widened = true,
                    _ => {}
                }
            }
        }
        if widened {
            return Some(LegacyGuardFact::Widened);
        }
        if !met_any {
            return None;
        }
        match survivors.as_slice() {
            [one] => Some(LegacyGuardFact::Narrowed(one.clone())),
            [] => Some(LegacyGuardFact::Bot),
            _ => None,
        }
    }

    fn legacy_case_meet(&self, current: TypeId, condition: NodeId) -> CaseMeet {
        let by_class = |name: &str| match self.legacy_guard_meet(current, name, false) {
            LegacyGuardMeet::Keep => CaseMeet::Keep,
            LegacyGuardMeet::Bot => CaseMeet::Bot,
            LegacyGuardMeet::Widened => CaseMeet::Widened,
        };
        match self.ast.get(condition) {
            Node::ConstantRead { .. } => {
                match self.typer.class_operand(
                    self.ast,
                    condition,
                    self.ast.get(condition).span(),
                    crate::class_operand::OperandKind::CaseEq,
                ) {
                    crate::class_operand::OperandResolution::Resolved { class, .. } => {
                        by_class(&class)
                    }
                    _ => CaseMeet::Unread,
                }
            }
            Node::NilLit { .. } => by_class("NilClass"),
            Node::TrueLit { .. } => by_class("TrueClass"),
            Node::FalseLit { .. } => by_class("FalseClass"),
            Node::IntegerLit { value, digits, .. } => match self.interner.get(current) {
                Type::Constant(scalar) => {
                    let equal = match scalar {
                        Scalar::Int(got) => *value == Some(*got),
                        Scalar::BigInt(got) => digits
                            .as_deref()
                            .is_some_and(|d| d == got)
                            || value.is_some_and(|v| v.to_string() == *got),
                        _ => false,
                    };
                    if equal {
                        CaseMeet::Keep
                    } else {
                        CaseMeet::Bot
                    }
                }
                _ => CaseMeet::Keep,
            },
            Node::Range { .. } => CaseMeet::Keep,
            Node::RegexpLit { .. } => CaseMeet::Keep,
            _ => CaseMeet::Unread,
        }
    }

    fn legacy_case_covers(&self, current: TypeId, condition: NodeId) -> bool {
        let carrier = self.typer.index.class_name_of(self.interner, current);
        let by_class = |name: &str| {
            carrier.is_some_and(|carrier| {
                matches!(
                    self.class_ordering(carrier, name),
                    ClassOrdering::Subclass | ClassOrdering::Equal
                )
            })
        };
        match self.ast.get(condition) {
            Node::ConstantRead { .. } => match self.typer.class_operand(
                self.ast,
                condition,
                self.ast.get(condition).span(),
                crate::class_operand::OperandKind::CaseEq,
            ) {
                crate::class_operand::OperandResolution::Resolved { class, .. } => by_class(&class),
                _ => false,
            },
            Node::NilLit { .. } => by_class("NilClass"),
            Node::TrueLit { .. } => by_class("TrueClass"),
            Node::FalseLit { .. } => by_class("FalseClass"),
            Node::IntegerLit { value, digits, .. } => match self.interner.get(current) {
                Type::Constant(scalar) => match scalar {
                    Scalar::Int(got) => *value == Some(*got),
                    Scalar::BigInt(got) => digits
                        .as_deref()
                        .is_some_and(|d| d == got)
                        || value.is_some_and(|v| v.to_string() == *got),
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        }
    }

    /// Legacy `guard_meet_precise` (`class_narrowing.rs`): what guarding a
    /// precise carrier with `class_name` does to the class-narrowing fact.
    fn legacy_guard_meet(&self, ty: TypeId, class_name: &str, exact: bool) -> LegacyGuardMeet {
        if !matches!(
            self.interner.get(ty),
            Type::Constant(_) | Type::Nominal { .. } | Type::Tuple(_) | Type::HashShape(_, _)
        ) {
            return LegacyGuardMeet::Keep;
        }
        let Some(carrier) = self.typer.index.class_name_of(self.interner, ty) else {
            return LegacyGuardMeet::Keep;
        };
        if exact {
            return if carrier != class_name {
                LegacyGuardMeet::Bot
            } else {
                LegacyGuardMeet::Keep
            };
        }
        let ordering = self.class_ordering(carrier, class_name);
        match self.interner.get(ty) {
            Type::Constant(_) | Type::Tuple(_) | Type::HashShape(_, _) => match ordering {
                ClassOrdering::Subclass | ClassOrdering::Equal => LegacyGuardMeet::Keep,
                ClassOrdering::Unknown => LegacyGuardMeet::Widened,
                ClassOrdering::Disjoint | ClassOrdering::Superclass => LegacyGuardMeet::Bot,
            },
            _ => match ordering {
                ClassOrdering::Disjoint => LegacyGuardMeet::Bot,
                ClassOrdering::Unknown => LegacyGuardMeet::Widened,
                _ => LegacyGuardMeet::Keep,
            },
        }
    }

    /// Legacy `narrow_nominal_to_class`: the meet of an existing `Narrowed`
    /// fact against a new guard class.
    fn legacy_meet_narrowed(
        &self,
        carrier: &str,
        class_name: &str,
        exact: bool,
    ) -> Option<LegacyGuardFact> {
        if carrier == class_name {
            return Some(LegacyGuardFact::Narrowed(carrier.to_string()));
        }
        if exact {
            return Some(LegacyGuardFact::Bot);
        }
        match self.class_ordering(carrier, class_name) {
            ClassOrdering::Equal | ClassOrdering::Subclass => {
                Some(LegacyGuardFact::Narrowed(carrier.to_string()))
            }
            ClassOrdering::Superclass => Some(LegacyGuardFact::Narrowed(class_name.to_string())),
            ClassOrdering::Disjoint => Some(LegacyGuardFact::Bot),
            ClassOrdering::Unknown => Some(LegacyGuardFact::Widened),
        }
    }

    /// `[truthy, falsey]` for a class guard over one slot (`class_slot_scopes`).
    #[allow(clippy::too_many_arguments)]
    fn class_slot_scopes(
        &mut self,
        scope: &Scope,
        slot: &ReceiverSlot,
        class_name: &str,
        exact: bool,
        mintable: bool,
        origin: NodeId,
        legacy_guard: bool,
    ) -> Analysis {
        let prior_class = (slot.kind == SlotKind::Local)
            .then(|| scope.class_narrowing(&slot.name).map(str::to_string))
            .flatten();
        let prior_widened = slot.kind == SlotKind::Local
            && scope.class_guard_widened(&slot.name);
        let prior_bot = slot.kind == SlotKind::Local && scope.has_local_bot_guard(&slot.name);
        let prior_origins = (slot.kind == SlotKind::Local)
            .then(|| scope.class_narrowing_origins(&slot.name).cloned())
            .flatten();
        let prior_assertion = (slot.kind == SlotKind::Local)
            .then(|| scope.class_assertion(&slot.name).map(str::to_string))
            .flatten();
        let assertion_conflict = prior_assertion
            .as_ref()
            .is_some_and(|prior| prior != class_name);
        let truthy = self.narrow_class(slot.current, class_name, exact);
        let falsey = self.narrow_not_class(slot.current, class_name, exact);
        let truthy_scope = self.narrow_guarded_slot(scope, slot, truthy);
        let mut truthy_scope =
            self.record_bot_guard(truthy_scope, slot, truthy, &[class_name.to_string()]);
        if slot.kind == SlotKind::Local
            && !matches!(
                self.interner.get(slot.current),
                Type::Dynamic(_) | Type::Top | Type::Bottom
            )
            && matches!(self.interner.get(truthy), Type::Dynamic(_))
        {
            truthy_scope = truthy_scope.with_declined_local(&slot.name);
        }
        let mut falsey_scope = self.narrow_guarded_slot(scope, slot, falsey);
        if slot.kind == SlotKind::Local {
            let class_names = [class_name.to_string()];
            if !legacy_guard {
                let restore = |edge: Scope| {
                    let edge = edge.without_local_class_fact(&slot.name);
                    if prior_bot {
                        edge.with_bot_guard_classes(
                            BotGuardSubject::Local,
                            &slot.name,
                            &class_names,
                        )
                    } else if prior_widened {
                        edge.with_widened_class_guard(&slot.name)
                    } else if let Some(prior) = prior_class.as_deref() {
                        edge.restore_class_narrowing_preserved(
                            &slot.name,
                            prior,
                            prior_origins.as_ref(),
                        )
                    } else {
                        edge
                    }
                };
                truthy_scope = restore(truthy_scope);
                falsey_scope = restore(falsey_scope);
                return Analysis::Edges(
                    truthy_scope.without_class_assertions(),
                    falsey_scope.without_class_assertions(),
                );
            }
            if prior_bot {
                truthy_scope = truthy_scope
                    .with_bot_guard_classes(BotGuardSubject::Local, &slot.name, &class_names);
            } else if prior_widened {
                truthy_scope = truthy_scope.with_widened_class_guard(&slot.name);
            } else {
                match self.legacy_guard_meet(slot.current, class_name, exact) {
                    LegacyGuardMeet::Bot => {
                        truthy_scope = truthy_scope.with_bot_guard_classes(
                            BotGuardSubject::Local,
                            &slot.name,
                            &class_names,
                        );
                    }
                    LegacyGuardMeet::Widened => {
                        truthy_scope = truthy_scope.with_widened_class_guard(&slot.name);
                    }
                    LegacyGuardMeet::Keep if assertion_conflict => {}
                    LegacyGuardMeet::Keep => {
                        if let Some(prior) = prior_class.clone() {
                            match self.legacy_meet_narrowed(&prior, class_name, exact) {
                                Some(LegacyGuardFact::Narrowed(class)) => {
                                    truthy_scope = truthy_scope.restore_class_narrowing(
                                        &slot.name,
                                        &class,
                                        origin,
                                        prior_origins.as_ref(),
                                    );
                                }
                                Some(LegacyGuardFact::Bot) => {
                                    truthy_scope = truthy_scope.with_bot_guard_classes(
                                        BotGuardSubject::Local,
                                        &slot.name,
                                        &class_names,
                                    );
                                }
                                Some(LegacyGuardFact::Widened) => {
                                    truthy_scope =
                                        truthy_scope.with_widened_class_guard(&slot.name);
                                }
                                None => {}
                            }
                        } else if mintable
                            && (matches!(
                                self.interner.get(slot.current),
                                Type::Dynamic(_) | Type::Top
                            ) || (prior_assertion.as_deref() == Some(class_name)
                                && self
                                    .typer
                                    .index
                                    .class_name_of(self.interner, slot.current)
                                    == Some(class_name)))
                        {
                            truthy_scope =
                                truthy_scope.with_class_narrowing(&slot.name, class_name, origin);
                        }
                    }
                }
            }
            if prior_bot {
                falsey_scope = falsey_scope
                    .with_bot_guard_classes(BotGuardSubject::Local, &slot.name, &class_names);
            } else if prior_widened {
                falsey_scope = falsey_scope.with_widened_class_guard(&slot.name);
            } else if let Some(prior) = prior_class {
                falsey_scope = falsey_scope.restore_class_narrowing_preserved(
                    &slot.name,
                    &prior,
                    prior_origins.as_ref(),
                );
            }
            truthy_scope = truthy_scope.with_class_assertion(&slot.name, class_name);
            falsey_scope = falsey_scope.without_class_assertions();
        }
        Analysis::Edges(truthy_scope, falsey_scope)
    }

    /// `===` (`analyse_case_equality_predicate`, narrowing.rb:2868). The class
    /// receiver form is `is_a?` with the operands transposed. Range and regexp
    /// literal receivers have only a truthy-edge refinement in the reference;
    /// the falsey edge keeps the entry type.
    fn analyse_case_equality_predicate(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        args: &[NodeId],
        scope: &Scope,
    ) -> Analysis {
        if args.len() != 1 {
            return Analysis::Identity;
        }
        let arg = args[0];
        if self.parenthesized_read(arg) {
            return Analysis::Identity;
        }
        let _ = node; // the receiver shape, not the call span, drives the forms below
        match self.ast.get(arg) {
            Node::LocalVariableRead { name, .. } => {
                let name = name.clone();
                let Some(current) = scope.local(&name) else {
                    return Analysis::Identity;
                };
                self.analyse_case_equality_receiver(receiver, scope, &name, current)
            }
            Node::Call { .. } => {
                let Some(class_name) = self.lexical_class_name(receiver) else {
                    return Analysis::Identity;
                };
                let Some((kind, receiver_name, method_name)) = self.stable_chain_address(arg)
                else {
                    return Analysis::Identity;
                };
                let current = self.type_of_node(arg, scope);
                let truthy = self.narrow_class(current, &class_name, false);
                let falsey = self.narrow_not_class(current, &class_name, false);
                Analysis::Edges(
                    scope.with_method_chain_narrowing(kind, &receiver_name, &method_name, truthy),
                    scope.with_method_chain_narrowing(kind, &receiver_name, &method_name, falsey),
                )
            }
            _ => {
                // `write_receiver_as_read` rewrites only the RECEIVER of a
                // predicate call. The argument of `===` is not rewritten, so
                // unlike `case (x = v)` a write here is not a narrowable slot.
                if matches!(
                    self.ast.get(arg),
                    Node::LocalVariableWrite { .. }
                        | Node::InstanceVariableWrite { .. }
                        | Node::VariableWrite { .. }
                ) {
                    return Analysis::Identity;
                }
                let Some(class_name) = self.lexical_class_name(receiver) else {
                    return Analysis::Identity;
                };
                let Some(slot) = self.predicate_receiver_slot(arg, scope, SlotMask::CLASS_GUARD) else {
                    return Analysis::Identity;
                };
                self.class_slot_scopes(
                    scope,
                    &slot,
                    &class_name,
                    false,
                    false,
                    node,
                    matches!(self.ast.get(arg), Node::LocalVariableRead { .. })
                        && !self.ast.paren_unwrapped(arg),
                )
            }
        }
    }

    fn analyse_case_equality_receiver(
        &mut self,
        receiver: NodeId,
        scope: &Scope,
        local_name: &str,
        current: TypeId,
    ) -> Analysis {
        if let Some(class_name) = self.lexical_class_name(receiver) {
            let slot = ReceiverSlot {
                kind: SlotKind::Local,
                name: local_name.to_string(),
                current,
            };
            return self.class_slot_scopes(
                scope,
                &slot,
                &class_name,
                false,
                false,
                receiver,
                true,
            );
        }
        if self.regexp_literal(receiver) {
            let narrowed = self.regexp_case_equality_type(current);
            return Analysis::Edges(scope.with_narrowed_local(local_name, narrowed), scope.clone());
        }
        if matches!(self.ast.get(receiver), Node::IntegerLit { .. })
            && self.integer_rooted_type(current)
        {
            return Analysis::Unsupported;
        }
        let Some(target_class) = self.case_equality_target_class(receiver) else {
            return Analysis::Identity;
        };
        let narrowed = self.narrow_class(current, &target_class, false);
        Analysis::Edges(
            scope.with_narrowed_local(local_name, narrowed),
            scope.with_narrowed_local(local_name, current),
        )
    }

    fn analysed_edges(
        &mut self,
        node: NodeId,
        scope: &Scope,
    ) -> (Scope, Scope, bool) {
        let analysis = self.analyse(node, scope);
        let supported = analysis.supported();
        let (truthy, falsey) = analysis.edges_or_identity(scope);
        (truthy, falsey, supported)
    }

    /// `analyse_and` (`narrowing.rb:4066`): truthy is the right operand's
    /// truthy edge under the left truthy edge; falsey joins the skipped-left
    /// edge with the ran-but-falsey right edge.
    fn analyse_and(&mut self, left: NodeId, right: NodeId, scope: &Scope) -> Analysis {
        let (truthy_left, falsey_left, left_supported) = self.analysed_edges(left, scope);
        let (truthy_right, falsey_right, right_supported) =
            self.analysed_edges(right, &truthy_left);
        // Scope#join is the plain per-field union; the nil-injecting branch
        // join is only for control-flow arms, not live boolean edges.
        let falsey = falsey_left.join(&falsey_right, self.interner);
        Analysis::Edges(truthy_right, falsey).with_support(left_supported && right_supported)
    }

    /// `analyse_or` (`narrowing.rb:4075`): truthy joins the skipped-left and
    /// ran-truthy-right paths; falsey is the right operand's falsey edge.
    fn analyse_or(&mut self, left: NodeId, right: NodeId, scope: &Scope) -> Analysis {
        let (truthy_left, falsey_left, left_supported) = self.analysed_edges(left, scope);
        let (truthy_right, falsey_right, right_supported) =
            self.analysed_edges(right, &falsey_left);
        let truthy = truthy_left.join(&truthy_right, self.interner);
        self.legacy_or_class_guard_edges(left, right, scope, truthy, falsey_right)
            .with_support(left_supported && right_supported)
    }

    /// `analyse_conditional` (`narrowing.rb:4110`), for an `if`/`unless` used
    /// as a predicate operand. The depth cap is the reference's
    /// `CONDITIONAL_GUARD_DEPTH = 2`; optimistic-origin vetoes stay on the
    /// evaluator's existing side-table defer.
    fn analyse_conditional(&mut self, node: NodeId, scope: &Scope) -> Analysis {
        if self.conditional_guard_height(node) > 2 {
            return Analysis::Identity;
        }
        let Node::If {
            predicate,
            then_body,
            else_body,
            is_unless,
            ..
        } = self.ast.get(node).clone()
        else {
            return Analysis::Unsupported;
        };
        let (truthy_p, falsey_p, predicate_supported) = self.analysed_edges(predicate, scope);
        let (then_entry, else_entry) = if is_unless {
            (falsey_p, truthy_p)
        } else {
            (truthy_p, falsey_p)
        };
        let then_edges = self.settled_body_edges(&then_body, &then_entry);
        let else_edges = self.settled_body_edges(&else_body, &else_entry);
        let truthy = self.join_live_edges(then_edges.truthy, else_edges.truthy);
        let falsey = self.join_live_edges(then_edges.falsey, else_edges.falsey);
        if truthy.is_none() && falsey.is_none() {
            return Analysis::Identity;
        }
        Analysis::Edges(
            truthy.unwrap_or_else(|| scope.clone()),
            falsey.unwrap_or_else(|| scope.clone()),
        )
        .with_support(predicate_supported && then_edges.supported && else_edges.supported)
    }

    fn settled_body_edges(&mut self, body: &[NodeId], scope: &Scope) -> OptionalEdges {
        if body.is_empty() {
            return OptionalEdges {
                truthy: None,
                falsey: Some(scope.clone()),
                supported: true,
            };
        }
        let tail = *body.last().expect("non-empty body");
        let (truthy, falsey, supported) = self.analysed_edges(tail, scope);
        let ty = self.type_of_node(tail, scope);
        match self.predicate_certainty(ty) {
            Some(true) => OptionalEdges {
                truthy: Some(truthy),
                falsey: None,
                supported,
            },
            Some(false) => OptionalEdges {
                truthy: None,
                falsey: Some(falsey),
                supported,
            },
            None => OptionalEdges {
                truthy: Some(truthy),
                falsey: Some(falsey),
                supported,
            },
        }
    }

    fn join_live_edges(&mut self, left: Option<Scope>, right: Option<Scope>) -> Option<Scope> {
        match (left, right) {
            (None, right) => right,
            (left, None) => left,
            (Some(left), Some(right)) => Some(left.join(&right, self.interner)),
        }
    }

    fn conditional_guard_height(&self, node: NodeId) -> usize {
        match self.ast.get(node) {
            Node::If {
                predicate,
                then_body,
                else_body,
                ..
            } => {
                1 + [*predicate]
                    .into_iter()
                    .chain(then_body.last().copied())
                    .chain(else_body.last().copied())
                    .map(|child| self.conditional_guard_height(child))
                    .max()
                    .unwrap_or(0)
            }
            Node::Statements { body, .. } | Node::BeginRescue { body, .. } => body
                .last()
                .map_or(0, |tail| self.conditional_guard_height(*tail)),
            Node::Logical { left, right, .. } => self
                .conditional_guard_height(*left)
                .max(self.conditional_guard_height(*right)),
            Node::Call {
                receiver: Some(receiver),
                method,
                ..
            } if method == "!" => self.conditional_guard_height(*receiver),
            _ => 0,
        }
    }

    /// `v&.foo`: a truthy result proves the direct receiver non-nil. The
    /// falsey edge is unchanged — it can mean either a nil receiver or a
    /// falsey method result.
    fn analyse_safe_nav_receiver(
        &mut self,
        receiver: NodeId,
        scope: &Scope,
        safe_nav: bool,
    ) -> Option<Analysis> {
        if !safe_nav {
            return None;
        }
        let narrowed = self.non_nil_slot_scope(receiver, scope)?;
        Some(Analysis::Edges(narrowed, scope.clone()))
    }

    /// Layer a safe-navigation receiver's non-nil proof over an existing
    /// predicate result (`apply_safe_nav_non_nil`, narrowing.rb:4038).
    fn apply_safe_nav_non_nil(
        &mut self,
        receiver: NodeId,
        scope: &Scope,
        edges: Analysis,
        safe_nav: bool,
    ) -> Analysis {
        if !safe_nav {
            return edges;
        }
        let (truthy, falsey, partial) = match edges {
            Analysis::Edges(truthy, falsey) => (truthy, falsey, false),
            Analysis::PartialEdges(truthy, falsey) => (truthy, falsey, true),
            other => return other,
        };
        let unchanged = |truthy, falsey| {
            if partial {
                Analysis::PartialEdges(truthy, falsey)
            } else {
                Analysis::Edges(truthy, falsey)
            }
        };
        let Some(slot) = self.predicate_receiver_slot(receiver, scope, SlotMask::ALL) else {
            return unchanged(truthy, falsey);
        };
        let non_nil = self.narrow_non_nil(slot.current);
        if non_nil == slot.current {
            return unchanged(truthy, falsey);
        }
        unchanged(self.narrow_slot(&truthy, &slot, non_nil, false), falsey)
    }

    /// The chain form (`analyse_safe_nav_chain`, narrowing.rb:3871): a truthy
    /// suffix result can prove the safe-navigation root non-nil when every
    /// inner suffix either raises on nil or is documented falsey on nil.
    fn analyse_safe_nav_chain(&mut self, node: NodeId, scope: &Scope) -> Option<Analysis> {
        let (receiver, suffixes) = self.safe_nav_chain(node, false)?;
        let edge = self.safe_nav_chain_edge(&suffixes)?;
        let narrowed = self.non_nil_slot_scope(receiver, scope)?;
        Some(match edge {
            EdgePolarity::Truthy => Analysis::Edges(narrowed, scope.clone()),
            EdgePolarity::Falsey => Analysis::Edges(scope.clone(), narrowed),
        })
    }

    /// `x&.y == non_nil` / `!=` (`analyse_safe_nav_chain_equality`, narrowing.rb:3948).
    fn analyse_safe_nav_chain_equality(
        &mut self,
        node: NodeId,
        receiver: NodeId,
        args: &[NodeId],
        scope: &Scope,
        method: &str,
    ) -> Option<Analysis> {
        if args.len() != 1 {
            return None;
        }
        let (root, suffixes) = self.safe_nav_chain(receiver, true)?;
        if !suffixes.iter().all(|name| !self.nilclass_method(name)) {
            return None;
        }
        let other_type = self.type_of_node(args[0], scope);
        if !self.provably_non_nil_type(other_type) {
            return None;
        }
        let narrowed = self.non_nil_slot_scope(root, scope)?;
        let _ = node;
        Some(if method == "==" {
            Analysis::Edges(narrowed, scope.clone())
        } else {
            Analysis::Edges(scope.clone(), narrowed)
        })
    }

    /// Walk outer plain-call suffixes down to the `&.` link. `suffixes` is
    /// outermost-first, as in the reference. The root must be a direct slot
    /// read; otherwise a scope cannot rewrite it.
    fn safe_nav_chain(&self, node: NodeId, allow_bare: bool) -> Option<(NodeId, Vec<String>)> {
        let mut suffixes = Vec::new();
        let mut current = node;
        loop {
            let Node::Call {
                receiver: Some(receiver),
                method,
                args,
                block_body,
                block_span,
                safe_nav,
                ..
            } = self.ast.get(current).clone()
            else {
                return None;
            };
            if safe_nav {
                if suffixes.is_empty() && !allow_bare {
                    return None;
                }
                return match self.ast.get(receiver) {
                    Node::LocalVariableRead { .. }
                    | Node::VariableRead { .. }
                    | Node::ConstantRead { .. }
                        if !self.parenthesized_read(receiver) =>
                    {
                        Some((receiver, suffixes))
                    }
                    _ => None,
                };
            }
            if !args.is_empty() || block_span.is_some() || !block_body.is_empty() {
                return None;
            }
            suffixes.push(method);
            current = receiver;
        }
    }

    fn safe_nav_chain_edge(&self, suffixes: &[String]) -> Option<EdgePolarity> {
        let (outermost, inner) = suffixes.split_first()?;
        if !inner.iter().all(|name| !self.nilclass_method(name)) {
            return None;
        }
        if outermost == "nil?" {
            return Some(EdgePolarity::Falsey);
        }
        if outermost == "present?" {
            return Some(EdgePolarity::Truthy);
        }
        if !self.nilclass_method(outermost) {
            return Some(EdgePolarity::Truthy);
        }
        None
    }

    fn nilclass_method(&self, method: &str) -> bool {
        // The reference treats a lookup failure as present (the declining
        // answer). CoreIndex is complete for NilClass in normal builds, so a
        // plain negative is usable here; a missing index means no proof.
        self.typer.index.class_has_method("NilClass", method)
    }

    /// The scope with the receiver slot narrowed to its non-nil fragment, or
    /// `None` when the receiver is not a slot or no nil can be removed.
    fn non_nil_slot_scope(&mut self, receiver: NodeId, scope: &Scope) -> Option<Scope> {
        let slot = self.predicate_receiver_slot(receiver, scope, SlotMask::ALL)?;
        let non_nil = self.narrow_non_nil(slot.current);
        (non_nil != slot.current).then(|| self.narrow_slot(scope, &slot, non_nil, false))
    }

    /// `receiver_slot` for a predicate receiver/argument. Unlike
    /// `analyse_parentheses`, `receiver_slot` does not see through `(x)` in
    /// the reference; write receivers are the exception because
    /// `write_receiver_as_read` unwraps them before dispatch.
    fn predicate_receiver_slot(
        &mut self,
        node: NodeId,
        scope: &Scope,
        kinds: SlotMask,
    ) -> Option<ReceiverSlot> {
        // `write_receiver_as_read` accepts compound local/ivar writes as well
        // as plain ones (`x ||= v`, `@x += v`). The rewrite is a predicate
        // receiver exception only: `receiver_slot` itself still sees reads,
        // and `case_subject_slot`'s write forms are plain writes alone.
        match self.ast.get(node) {
            Node::LocalVariableOpWrite { name, .. } if kinds.local => {
                return scope.local(name).map(|current| ReceiverSlot {
                    kind: SlotKind::Local,
                    name: name.clone(),
                    current,
                });
            }
            Node::UnmodeledWrite {
                ivar_write: Some(write),
                ..
            } if kinds.ivar => {
                return scope.ivar(&write.name).map(|current| ReceiverSlot {
                    kind: SlotKind::Ivar,
                    name: write.name.clone(),
                    current,
                });
            }
            _ => {}
        }
        if self.parenthesized_read(node) {
            return None;
        }
        self.receiver_slot(node, scope, kinds)
    }

    fn parenthesized_read(&self, node: NodeId) -> bool {
        self.ast.paren_unwrapped(node)
            && matches!(
                self.ast.get(node),
                Node::LocalVariableRead { .. } | Node::VariableRead { .. } | Node::ConstantRead { .. }
            )
    }

    /// `receiver_slot` (`narrowing.rb:1209`). A local/ivar must be bound. An
    /// unbound global or constant reads through `scope.type_of`, as in the
    /// reference; in this shadow evaluator that is usually Dynamic.
    fn receiver_slot(
        &mut self,
        node: NodeId,
        scope: &Scope,
        kinds: SlotMask,
    ) -> Option<ReceiverSlot> {
        match self.ast.get(node) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. }
                if kinds.local =>
            {
                scope.local(name).map(|current| ReceiverSlot {
                    kind: SlotKind::Local,
                    name: name.clone(),
                    current,
                })
            }
            Node::VariableRead { name, .. } | Node::InstanceVariableWrite { name, .. }
                if name.starts_with('@') && !name.starts_with("@@") && kinds.ivar =>
            {
                scope.ivar(name).map(|current| ReceiverSlot {
                    kind: SlotKind::Ivar,
                    name: name.clone(),
                    current,
                })
            }
            Node::VariableRead { name, .. } if name.starts_with('$') && kinds.global =>
            {
                let name = name.clone();
                let current = match scope.global(&name) {
                    Some(current) => current,
                    None => self.type_of_node(node, scope),
                };
                Some(ReceiverSlot {
                    kind: SlotKind::Global,
                    name,
                    current,
                })
            }
            Node::ConstantRead { .. } if kinds.constant => {
                let key = self.constant_key(node)?;
                let current = match scope.constant_narrowing(&key) {
                    Some(current) => current,
                    None => self.type_of_node(node, scope),
                };
                Some(ReceiverSlot {
                    kind: SlotKind::Constant,
                    name: key,
                    current,
                })
            }
            _ => None,
        }
    }

    /// `narrow_slot`: rebind a local, and use the guard-record forms for a
    /// narrowed global or constant. `guarded` selects the class-guard ivar
    /// form (`narrow_guarded_slot`); truthiness/nil/safe-nav ivar guards use
    /// the unrecorded write form.
    fn narrow_slot(
        &mut self,
        scope: &Scope,
        slot: &ReceiverSlot,
        ty: TypeId,
        guarded: bool,
    ) -> Scope {
        match slot.kind {
            SlotKind::Local => {
                let narrowed = scope.with_narrowed_local(&slot.name, ty);
                // A narrowing derives from the binding it reads, so it cannot
                // vouch for a local an earlier edge already could not: the
                // per-local poison rides the narrowed binding. This is what
                // keeps the unknown-class widening's leniency alive through a
                // conjunct chain (`y.is_a?(Unresolved) && y.is_a?(Integer)`).
                if scope.local_declined(&slot.name) {
                    narrowed.with_declined_local(&slot.name)
                } else {
                    narrowed
                }
            }
            SlotKind::Ivar if guarded => {
                if ty == slot.current {
                    scope.clone()
                } else {
                    scope.with_guarded_ivar(&slot.name, ty, slot.current)
                }
            }
            SlotKind::Ivar => scope.with_ivar(&slot.name, ty),
            SlotKind::Global => {
                if ty == slot.current {
                    scope.clone()
                } else {
                    let record = !matches!(slot.name.as_str(), "$_" | "$~" | "$!" | "$@");
                    scope.with_guarded_global(&slot.name, ty, slot.current, record)
                }
            }
            SlotKind::Constant => {
                if ty == slot.current {
                    scope.clone()
                } else {
                    scope.with_constant_narrowing(&slot.name, ty, slot.current)
                }
            }
        }
    }

    fn narrow_guarded_slot(&mut self, scope: &Scope, slot: &ReceiverSlot, ty: TypeId) -> Scope {
        self.narrow_slot(scope, slot, ty, true)
    }

    fn record_bot_guard(
        &mut self,
        scope: Scope,
        slot: &ReceiverSlot,
        ty: TypeId,
        class_names: &[String],
    ) -> Scope {
        if matches!(self.interner.get(ty), Type::Bottom) && !class_names.is_empty() {
            scope.with_bot_guard_classes(slot.kind.bot_subject(), &slot.name, class_names)
        } else {
            scope
        }
    }

    /// A stable single-hop chain `<local/ivar>.<method>` with no arguments or
    /// block (`stable_chain_address`, narrowing.rb:2750).
    fn stable_chain_address(&self, chain: NodeId) -> Option<(ChainReceiverKind, String, String)> {
        stable_chain_address(self.ast, chain)
    }

    // ---------------------------------------------------------------------
    // Type-level narrowing primitives (`narrowing.rb:93-399`).

    /// `narrow_truthy`: remove exactly the Ruby-falsey inhabitants.
    pub(crate) fn narrow_truthy(&mut self, ty: TypeId) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => {
                self.interner.bottom()
            }
            Type::Refined { refinement, .. }
                if refinement == rigor_types::RefinementId::RBS_TRUTHY
                    || refinement == rigor_types::RefinementId::STATIC_TRUTHY =>
            {
                ty
            }
            Type::Refined { refinement, .. }
                if refinement == rigor_types::RefinementId::RBS_FALSEY
                    || refinement == rigor_types::RefinementId::STATIC_FALSEY =>
            {
                self.interner.bottom()
            }
            Type::Nominal { .. } if self.falsey_nominal_type(ty) => self.interner.bottom(),
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_truthy(member))
                    .collect();
                self.union_members(narrowed)
            }
            _ => ty,
        }
    }

    /// `narrow_falsey`: keep exactly the Ruby-falsey inhabitants. Top/Dynamic
    /// stay conservative; truthy-only structural carriers collapse to Bot.
    pub(crate) fn narrow_falsey(&mut self, ty: TypeId) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => ty,
            Type::Constant(_) => self.interner.bottom(),
            Type::Refined { refinement, .. }
                if refinement == rigor_types::RefinementId::RBS_TRUTHY
                    || refinement == rigor_types::RefinementId::STATIC_TRUTHY =>
            {
                self.interner.bottom()
            }
            Type::Refined { refinement, .. }
                if refinement == rigor_types::RefinementId::RBS_FALSEY
                    || refinement == rigor_types::RefinementId::STATIC_FALSEY =>
            {
                ty
            }
            Type::Nominal { .. } => {
                if self.falsey_nominal_type(ty) {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_falsey(member))
                    .collect();
                self.union_members(narrowed)
            }
            Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => self.interner.bottom(),
            _ => ty,
        }
    }

    /// `narrow_nil`: Top/Dynamic narrow to Constant[nil]; carriers that cannot
    /// inhabit nil collapse to Bot.
    pub(crate) fn narrow_nil(&mut self, ty: TypeId) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(Scalar::Nil) => ty,
            Type::Constant(_) => self.interner.bottom(),
            Type::Nominal { .. } => {
                if self.nominal_class_name(ty).as_deref() == Some("NilClass") {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_nil(member))
                    .collect();
                self.union_members(narrowed)
            }
            Type::Dynamic(_) | Type::Top => self.interner.nil(),
            Type::Bottom => ty,
            _ => self.interner.bottom(),
        }
    }

    /// `narrow_non_nil`: remove only the nil inhabitants; false is not nil.
    pub(crate) fn narrow_non_nil(&mut self, ty: TypeId) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(Scalar::Nil) => self.interner.bottom(),
            Type::Nominal { .. } if self.nominal_class_name(ty).as_deref() == Some("NilClass") => {
                self.interner.bottom()
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_non_nil(member))
                    .collect();
                self.union_members(narrowed)
            }
            _ => ty,
        }
    }

    /// `Narrowing.predicate_certainty`: `Some(true)` when no inhabitant is
    /// falsey, `Some(false)` when no inhabitant is truthy, otherwise `None`.
    fn predicate_certainty(&mut self, ty: TypeId) -> Option<bool> {
        if matches!(self.interner.get(ty), Type::Bottom) {
            return None;
        }
        let truthy_narrowed = self.narrow_truthy(ty);
        let falsey_narrowed = self.narrow_falsey(ty);
        let truthy_bot = matches!(self.interner.get(truthy_narrowed), Type::Bottom);
        let falsey_bot = matches!(self.interner.get(falsey_narrowed), Type::Bottom);
        if truthy_bot && !falsey_bot {
            Some(false)
        } else if !truthy_bot && falsey_bot {
            Some(true)
        } else {
            None
        }
    }

    /// Positive class-membership narrowing (`narrow_class`, narrowing.rb:344).
    fn narrow_class(&mut self, ty: TypeId, class_name: &str, exact: bool) -> TypeId {
        self.narrow_class_polarity(ty, class_name, exact, true)
    }

    /// Negative class-membership narrowing (`narrow_not_class`, narrowing.rb:370).
    fn narrow_not_class(&mut self, ty: TypeId, class_name: &str, exact: bool) -> TypeId {
        self.narrow_class_polarity(ty, class_name, exact, false)
    }

    fn narrow_class_polarity(
        &mut self,
        ty: TypeId,
        class_name: &str,
        exact: bool,
        positive: bool,
    ) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(_) => self.narrow_constant_class(ty, class_name, exact, positive),
            Type::Nominal { .. } => self.narrow_nominal_class(ty, class_name, exact, positive),
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_class_polarity(member, class_name, exact, positive))
                    .collect();
                self.union_members(narrowed)
            }
            Type::Tuple(_) => self.narrow_shape_class(ty, "Array", class_name, exact, positive),
            Type::HashShape(_, _) => self.narrow_shape_class(ty, "Hash", class_name, exact, positive),
            Type::Singleton(_) => self.narrow_singleton_class(ty, class_name, exact, positive),
            Type::Dynamic(_) | Type::Top if positive => self.nominal_or_untyped(class_name),
            _ => ty,
        }
    }

    fn narrow_constant_class(
        &mut self,
        ty: TypeId,
        class_name: &str,
        exact: bool,
        positive: bool,
    ) -> TypeId {
        let Some(ruby_class) = self.constant_class_name(ty) else {
            return ty;
        };
        if positive {
            if self.subclass_of(ruby_class, class_name, exact) {
                ty
            } else if self.declines_bot(ruby_class, class_name, exact) {
                self.interner.untyped()
            } else {
                self.interner.bottom()
            }
        } else if self.subclass_of(ruby_class, class_name, exact) {
            self.interner.bottom()
        } else {
            ty
        }
    }

    fn narrow_nominal_class(
        &mut self,
        ty: TypeId,
        class_name: &str,
        exact: bool,
        positive: bool,
    ) -> TypeId {
        let Some(nominal_name) = self.nominal_class_name(ty) else {
            return ty;
        };
        if positive {
            if nominal_name == class_name {
                return ty;
            }
            if exact {
                if self.is_module(class_name) {
                    return self.interner.bottom();
                }
                return if self.class_ordering(&nominal_name, class_name)
                    == ClassOrdering::Superclass
                {
                    self.nominal_or_untyped(class_name)
                } else {
                    self.interner.bottom()
                };
            }
            match self.class_ordering(&nominal_name, class_name) {
                ClassOrdering::Superclass => self.nominal_or_untyped(class_name),
                ClassOrdering::Disjoint => self.interner.bottom(),
                ClassOrdering::Equal | ClassOrdering::Subclass => ty,
                ClassOrdering::Unknown => self.interner.untyped(),
            }
        } else {
            if nominal_name == class_name {
                return self.interner.bottom();
            }
            if exact {
                return ty;
            }
            match self.class_ordering(&nominal_name, class_name) {
                ClassOrdering::Equal | ClassOrdering::Subclass => self.interner.bottom(),
                _ => ty,
            }
        }
    }

    fn narrow_shape_class(
        &mut self,
        ty: TypeId,
        projected_class: &str,
        class_name: &str,
        exact: bool,
        positive: bool,
    ) -> TypeId {
        if positive {
            if self.subclass_of(projected_class, class_name, exact) {
                ty
            } else if self.declines_bot(projected_class, class_name, exact) {
                self.interner.untyped()
            } else {
                self.interner.bottom()
            }
        } else if self.subclass_of(projected_class, class_name, exact) {
            self.interner.bottom()
        } else {
            ty
        }
    }

    fn narrow_singleton_class(
        &mut self,
        ty: TypeId,
        class_name: &str,
        exact: bool,
        positive: bool,
    ) -> TypeId {
        if positive {
            if self.subclass_of("Class", class_name, exact) {
                return ty;
            }
            if self.declines_bot("Class", class_name, exact) {
                return self.interner.untyped();
            }
            if self.singleton_extend_declines_bot(ty, class_name, exact) {
                return self.interner.untyped();
            }
            self.interner.bottom()
        } else if self.subclass_of("Class", class_name, exact) {
            self.interner.bottom()
        } else {
            ty
        }
    }

    /// The project-source half of `singleton_extend_declines_bot?`. The port's
    /// CoreIndex does not yet expose RBS `extend` edges; those remain coverage
    /// loss inside the shadow report, never a production diagnostic.
    fn singleton_extend_declines_bot(&mut self, ty: TypeId, class_name: &str, exact: bool) -> bool {
        if exact {
            return false;
        }
        let Type::Singleton(class) = self.interner.get(ty).clone() else {
            return false;
        };
        let Some(singleton_name) = self.class_name_for_id(class) else {
            return false;
        };
        self.typer
            .source
            .extended_names(&singleton_name)
            .into_iter()
            .any(|module| {
                matches!(
                    self.class_ordering(&module, class_name),
                    ClassOrdering::Equal | ClassOrdering::Subclass | ClassOrdering::Unknown
                )
            })
    }

    fn subclass_of(&mut self, ruby_class: &str, target: &str, exact: bool) -> bool {
        if exact {
            return ruby_class == target;
        }
        matches!(
            self.class_ordering(ruby_class, target),
            ClassOrdering::Equal | ClassOrdering::Subclass
        )
    }

    fn declines_bot(&mut self, ruby_class: &str, target: &str, exact: bool) -> bool {
        !exact && self.class_ordering(ruby_class, target) == ClassOrdering::Unknown
    }

    fn class_ordering(&self, lhs: &str, rhs: &str) -> ClassOrdering {
        if lhs == rhs {
            ClassOrdering::Equal
        } else {
            self.typer.index.class_ordering(lhs, rhs)
        }
    }

    fn is_module(&self, class_name: &str) -> bool {
        self.typer.index.is_module(class_name)
            || self.typer.index.is_qualified_module(class_name)
            || self.typer.source.project_declares_module(class_name) == Some(true)
    }

    // ---------------------------------------------------------------------
    // `case`/`when` type accumulation.

    fn case_subject_slot(&mut self, subject: NodeId, scope: &Scope) -> Option<ReceiverSlot> {
        match self.ast.get(subject) {
            Node::LocalVariableRead { name, .. } | Node::LocalVariableWrite { name, .. } => {
                scope.local(name).map(|current| ReceiverSlot {
                    kind: SlotKind::Local,
                    name: name.clone(),
                    current,
                })
            }
            Node::InstanceVariableWrite { name, .. } => scope
                .ivar(name)
                .or_else(|| self.case_ivar_type(name))
                .map(|current| ReceiverSlot {
                    kind: SlotKind::Ivar,
                    name: name.clone(),
                    current,
                }),
            Node::VariableRead { name, .. }
                if name.starts_with('@') && !name.starts_with("@@") =>
            {
                scope
                    .ivar(name)
                    .or_else(|| self.case_ivar_type(name))
                    .map(|current| ReceiverSlot {
                        kind: SlotKind::Ivar,
                        name: name.clone(),
                        current,
                    })
            }
            Node::VariableRead { name, .. } if name.starts_with('$') => {
                let name = name.clone();
                let current = scope
                    .global(&name)
                    .or_else(|| self.case_global_type(&name))
                    .unwrap_or_else(|| self.type_of_node(subject, scope));
                Some(ReceiverSlot {
                    kind: SlotKind::Global,
                    name,
                    current,
                })
            }
            _ => self.receiver_slot(subject, scope, SlotMask::ALL),
        }
    }

    /// `Narrowing.case_when_types` (`narrowing.rb`): the truthy union and
    /// falsey edge of one clause's conditions over the subject type. The
    /// catalogue follows the reference: integer literal / integer range on an
    /// integer-rooted subject, a Symbol literal on a finite trusted-literal
    /// domain, Regexp (falsey unchanged), then class / nil / true / false /
    /// range conditions. A range that missed the integer rule keeps the
    /// running falsey edge and is not fully narrowable (`CaseLiterals.class_fallback`).
    /// A condition with no rule is unread: it keeps the entry type on both
    /// edges and makes the falsey edge incomplete.
    fn case_when_types(
        &mut self,
        current: TypeId,
        conditions: &[NodeId],
    ) -> (TypeId, TypeId, bool) {
        let mut truthy_members = Vec::new();
        let mut falsey_type = current;
        let mut fully_narrowable = true;
        let mut unread = false;

        for &condition in conditions {
            if let Some((low, high)) = self.case_equality_integer_range(condition) {
                if self.integer_rooted_type(current) {
                    let truthy = match low {
                        Some(low) => self.narrow_integer_comparison(current, IntCmp::Ge, low),
                        None => current,
                    };
                    let truthy = match high {
                        Some(high) => self.narrow_integer_comparison(truthy, IntCmp::Le, high),
                        None => truthy,
                    };
                    let falsey = self.integer_outside_range(falsey_type, low, high);
                    truthy_members.push(truthy);
                    falsey_type = falsey;
                    continue;
                }
            }
            if let Some(literal) = self.integer_literal_condition(condition) {
                if self.integer_rooted_type(current) {
                    let truthy = self.narrow_integer_equal(current, &literal);
                    let falsey = self.narrow_integer_not_equal(falsey_type, &literal);
                    truthy_members.push(truthy);
                    falsey_type = falsey;
                    continue;
                }
            }
            if let Node::SymbolLit { raw, .. } = self.ast.get(condition).clone() {
                if self.finite_trusted_literal_domain(current) {
                    let symbol = Scalar::Sym(raw);
                    let truthy = self.narrow_finite_equal(current, &symbol, true);
                    let falsey = self.narrow_finite_equal(falsey_type, &symbol, false);
                    truthy_members.push(truthy);
                    falsey_type = falsey;
                    continue;
                }
            }
            if self.regexp_literal(condition) {
                let truthy = self.regexp_case_equality_type(current);
                truthy_members.push(truthy);
                continue;
            }
            if let Some(target) = self.when_condition_class(condition) {
                let truthy = self.narrow_class(current, &target, false);
                if matches!(self.ast.get(condition), Node::Range { .. }) {
                    // `CaseLiterals.class_fallback`: a failed Range#=== proves
                    // only that the value lies outside the endpoints, not that
                    // it is not a String / Numeric, so the falsey edge stays
                    // the running accumulator and the clause is not fully
                    // narrowable.
                    fully_narrowable = false;
                } else {
                    falsey_type = self.narrow_not_class(falsey_type, &target, false);
                }
                truthy_members.push(truthy);
                continue;
            }
            unread = true;
            fully_narrowable = false;
        }

        let body = if truthy_members.is_empty() {
            current
        } else if unread {
            self.interner.untyped()
        } else {
            self.union_members(truthy_members)
        };
        let next = if fully_narrowable {
            falsey_type
        } else {
            current
        };
        // The port now follows the reference's whole condition catalogue:
        // an unread condition (or a Range's `class_fallback`) keeps the entry
        // type on the falsey edge exactly as the reference does, so the two
        // scopes are the reference's and no dependent reader needs the
        // decline poison.
        (body, next, true)
    }

    /// `exhausted_when_case?` (`narrowing.rb:548`): whether the falsey scope
    /// after the last clause reads the case subject as `Bot`. The subject
    /// slot is the reference's `case_subject_slot` — a local, instance,
    /// global or constant read, or a local/ivar write, through single
    /// parentheses. An inferred parameter's `Bot` proves nothing (ADR-67).
    pub(crate) fn case_exhausted_when(&mut self, subject: NodeId, scope: &Scope) -> bool {
        let Some(slot) = self.case_subject_slot(subject, scope) else {
            return false;
        };
        if !matches!(self.interner.get(slot.current), Type::Bottom) {
            return false;
        }
        if matches!(slot.kind, SlotKind::Local | SlotKind::Ivar)
            && scope.inferred_param(&slot.name)
        {
            return false;
        }
        true
    }

    /// The subject slot's current type in `scope`, for the evaluator's
    /// wide-subject check (a missing slot reads as `None`).
    pub(crate) fn case_subject_current(
        &mut self,
        subject: NodeId,
        scope: &Scope,
    ) -> Option<TypeId> {
        self.case_subject_slot(subject, scope).map(|slot| slot.current)
    }

    /// `case_equality_integer_range` (`narrowing.rb:2405`): `(low, high)` for
    /// a Range whose endpoints are both absent or Integer literals, with
    /// `...` decrementing a finite high. `None` for any other shape. `None`
    /// inside a present endpoint is the reference's symbolic infinity.
    fn case_equality_integer_range(&self, condition: NodeId) -> Option<(Option<i128>, Option<i128>)> {
        let Node::Range { left, right, exclude_end, .. } = self.ast.get(condition) else {
            return None;
        };
        let endpoint = |node: Option<&NodeId>| -> Option<Option<i128>> {
            match node {
                None => Some(None),
                Some(&id) => match self.ast.get(id) {
                    Node::IntegerLit { value: Some(v), .. } => Some(Some(*v as i128)),
                    Node::IntegerLit { digits: Some(d), .. } => {
                        d.parse::<i128>().ok().map(Some)
                    }
                    _ => None,
                },
            }
        };
        let low = endpoint(left.as_ref())?;
        let mut high = endpoint(right.as_ref())?;
        if *exclude_end {
            if let Some(h) = high {
                high = Some(h.checked_sub(1)?);
            }
        }
        Some((low, high))
    }

    /// `case_equality_integer_literal`: the Scalar of an Integer literal
    /// condition, or `None` for any other node.
    fn integer_literal_condition(&self, condition: NodeId) -> Option<Scalar> {
        match self.ast.get(condition) {
            Node::IntegerLit { value: Some(v), .. } => Some(Scalar::Int(*v)),
            Node::IntegerLit { digits: Some(d), .. } => Some(Scalar::BigInt(d.clone())),
            _ => None,
        }
    }

    fn integer_literal_i128(literal: &Scalar) -> Option<i128> {
        match literal {
            Scalar::Int(v) => Some(*v as i128),
            Scalar::BigInt(d) => d.parse::<i128>().ok(),
            _ => None,
        }
    }

    /// `narrow_integer_equal` (`narrowing.rb:302`): equality with an Integer
    /// literal on an integer-rooted carrier.
    fn narrow_integer_equal(&mut self, ty: TypeId, literal: &Scalar) -> TypeId {
        let Some(value) = Self::integer_literal_i128(literal) else {
            return match self.interner.get(ty).clone() {
                Type::Constant(scalar) => {
                    if scalar == *literal {
                        ty
                    } else {
                        self.interner.bottom()
                    }
                }
                Type::Union(members) => {
                    let narrowed = members
                        .iter()
                        .map(|&member| self.narrow_integer_equal(member, literal))
                        .collect();
                    self.union_members(narrowed)
                }
                Type::Nominal { .. } => {
                    if self.nominal_class_name(ty).as_deref() == Some("Integer") {
                        self.interner.intern(Type::Constant(literal.clone()))
                    } else {
                        ty
                    }
                }
                _ => ty,
            };
        };
        match self.interner.get(ty).clone() {
            Type::Constant(scalar) => {
                if Self::integer_literal_i128(&scalar) == Some(value) || scalar == *literal {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::IntegerRange { min, max } => {
                let covers = min.is_none_or(|m| (m as i128) <= value)
                    && max.is_none_or(|m| value <= (m as i128));
                if covers {
                    self.interner.intern(Type::Constant(literal.clone()))
                } else {
                    self.interner.bottom()
                }
            }
            Type::Nominal { .. } => {
                if self.nominal_class_name(ty).as_deref() == Some("Integer")
                    && matches!(self.interner.get(ty), Type::Nominal { args, .. } if args.is_empty())
                {
                    self.interner.intern(Type::Constant(literal.clone()))
                } else {
                    ty
                }
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_integer_equal(member, literal))
                    .collect();
                self.union_members(narrowed)
            }
            _ => ty,
        }
    }

    /// `narrow_integer_not_equal` (`narrowing.rb:313`): remove an Integer
    /// literal from a constant / contiguous range / union.
    fn narrow_integer_not_equal(&mut self, ty: TypeId, literal: &Scalar) -> TypeId {
        let Some(value) = Self::integer_literal_i128(literal) else {
            return ty;
        };
        match self.interner.get(ty).clone() {
            Type::Constant(scalar) => {
                if Self::integer_literal_i128(&scalar) == Some(value) || scalar == *literal {
                    self.interner.bottom()
                } else {
                    ty
                }
            }
            Type::IntegerRange { min, max } => {
                if min.is_some_and(|m| (m as i128) > value)
                    || max.is_some_and(|m| (m as i128) < value)
                {
                    return ty;
                }
                let min_eq = min.is_some_and(|m| (m as i128) == value);
                let max_eq = max.is_some_and(|m| (m as i128) == value);
                if min_eq && max_eq {
                    return self.interner.bottom();
                }
                if min_eq {
                    let Some(next) = value.checked_add(1) else {
                        return ty;
                    };
                    if next > i64::MAX as i128 {
                        return ty;
                    }
                    return self.build_narrowing_integer_range(Some(next as i64), max);
                }
                if max_eq {
                    let Some(prev) = value.checked_sub(1) else {
                        return ty;
                    };
                    if prev < i64::MIN as i128 {
                        return ty;
                    }
                    return self.build_narrowing_integer_range(min, Some(prev as i64));
                }
                ty
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_integer_not_equal(member, literal))
                    .collect();
                self.union_members(narrowed)
            }
            _ => ty,
        }
    }

    /// `narrow_integer_comparison` (`narrowing.rb:250`): intersect an
    /// integer-rooted carrier with `x <cmp> bound`.
    fn narrow_integer_comparison(&mut self, ty: TypeId, cmp: IntCmp, bound: i128) -> TypeId {
        match self.interner.get(ty).clone() {
            Type::Constant(scalar) => {
                let Some(value) = Self::integer_literal_i128(&scalar) else {
                    return self.interner.bottom();
                };
                let ok = match cmp {
                    IntCmp::Lt => value < bound,
                    IntCmp::Le => value <= bound,
                    IntCmp::Gt => value > bound,
                    IntCmp::Ge => value >= bound,
                };
                if ok {
                    ty
                } else {
                    self.interner.bottom()
                }
            }
            Type::IntegerRange { min, max } => {
                let lower = min.map(|m| m as i128);
                let upper = max.map(|m| m as i128);
                let (new_lower, new_upper) = match cmp {
                    IntCmp::Lt => (lower, Self::min_bound(upper, bound.checked_sub(1))),
                    IntCmp::Le => (lower, Self::min_bound(upper, Some(bound))),
                    IntCmp::Gt => (Self::max_bound(lower, bound.checked_add(1)), upper),
                    IntCmp::Ge => (Self::max_bound(lower, Some(bound)), upper),
                };
                if let (Some(lo), Some(hi)) = (new_lower, new_upper) {
                    if lo > hi {
                        return self.interner.bottom();
                    }
                }
                let min_out = new_lower.and_then(|v| i64::try_from(v).ok());
                let max_out = new_upper.and_then(|v| i64::try_from(v).ok());
                if new_lower.is_some() && min_out.is_none() {
                    return ty;
                }
                if new_upper.is_some() && max_out.is_none() {
                    return ty;
                }
                self.build_narrowing_integer_range(min_out, max_out)
            }
            Type::Nominal { .. } => {
                if self.nominal_class_name(ty).as_deref() == Some("Integer")
                    && matches!(self.interner.get(ty), Type::Nominal { args, .. } if args.is_empty())
                {
                    let universal =
                        self.interner.intern(Type::IntegerRange { min: None, max: None });
                    self.narrow_integer_comparison(universal, cmp, bound)
                } else {
                    ty
                }
            }
            Type::Union(members) => {
                let narrowed = members
                    .iter()
                    .map(|&member| self.narrow_integer_comparison(member, cmp, bound))
                    .collect();
                self.union_members(narrowed)
            }
            _ => ty,
        }
    }

    fn min_bound(a: Option<i128>, b: Option<i128>) -> Option<i128> {
        match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        }
    }

    fn max_bound(a: Option<i128>, b: Option<i128>) -> Option<i128> {
        match (a, b) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, b) => b,
        }
    }

    fn build_narrowing_integer_range(
        &mut self,
        min: Option<i64>,
        max: Option<i64>,
    ) -> TypeId {
        match (min, max) {
            (Some(lo), Some(hi)) if lo == hi => {
                self.interner.intern(Type::Constant(Scalar::Int(lo)))
            }
            (min, max) => self.interner.intern(Type::IntegerRange { min, max }),
        }
    }

    /// `CaseLiterals.integer_outside_range`: the falsey edge of a failed
    /// Integer range test, keeping the part below the low bound and above the
    /// high bound.
    fn integer_outside_range(
        &mut self,
        ty: TypeId,
        low: Option<i128>,
        high: Option<i128>,
    ) -> TypeId {
        if let Type::Union(members) = self.interner.get(ty).clone() {
            let narrowed = members
                .iter()
                .map(|&member| self.integer_outside_range(member, low, high))
                .collect();
            return self.union_members(narrowed);
        }
        let below = match low {
            Some(low) => self.narrow_integer_comparison(ty, IntCmp::Lt, low),
            None => self.interner.bottom(),
        };
        let above = match high {
            Some(high) => self.narrow_integer_comparison(ty, IntCmp::Gt, high),
            None => self.interner.bottom(),
        };
        self.union_members(vec![below, above])
    }

    /// The class list `record_bot_guard` receives. The reference builds it
    /// from static class names and `case_equality_target_class` alone; one
    /// unread condition (including a bare nil/true/false literal, whose value
    /// narrowing is not a class guard verdict) vetoes the record entirely.
    fn bot_guard_class_names(&mut self, conditions: &[NodeId]) -> Vec<String> {
        let mut names = Vec::new();
        for &condition in conditions {
            let name = self.lexical_class_name(condition).or_else(|| {
                if self.regexp_literal(condition) {
                    Some("String".to_string())
                } else {
                    self.case_equality_target_class(condition)
                }
            });
            let Some(name) = name else {
                return Vec::new();
            };
            names.push(name);
        }
        names
    }

    /// `when_condition_class`: a static class/module, an integer/float range
    /// (`Numeric`), a string range (`String`), or a nil/true/false literal.
    fn when_condition_class(&mut self, condition: NodeId) -> Option<String> {
        if let Some(class_name) = self.lexical_class_name(condition) {
            return Some(class_name);
        }
        match self.ast.get(condition) {
            Node::NilLit { .. } => Some("NilClass".to_string()),
            Node::TrueLit { .. } => Some("TrueClass".to_string()),
            Node::FalseLit { .. } => Some("FalseClass".to_string()),
            Node::Range { left, right, .. } => {
                let numeric = left.iter().chain(right.iter()).any(|&bound| {
                    matches!(
                        self.ast.get(bound),
                        Node::IntegerLit { .. } | Node::FloatLit { .. }
                    )
                });
                if numeric {
                    return Some("Numeric".to_string());
                }
                let string = left
                    .iter()
                    .chain(right.iter())
                    .any(|&bound| matches!(self.ast.get(bound), Node::StringLit { .. }));
                string.then(|| "String".to_string())
            }
            _ => None,
        }
    }

    // ---------------------------------------------------------------------
    // Constants, class names and small type helpers.

    fn constant_key(&self, node: NodeId) -> Option<String> {
        constant_key(self.ast, node)
    }

    fn static_class_name(&self, node: NodeId) -> Option<(String, bool)> {
        let Node::ConstantRead {
            name,
            dynamic_base,
            rooted,
            ..
        } = self.ast.get(node)
        else {
            return None;
        };
        // Unlike the literal/range class table, `static_class_name` does not
        // unwrap parentheses in the reference: `x.is_a?((String))` is not a
        // class-guard shape there. The lowering unwraps the node but keeps
        // that provenance bit.
        if *dynamic_base || name.is_empty() || self.ast.paren_unwrapped(node) {
            None
        } else {
            Some((name.to_string(), *rooted))
        }
    }

    /// `rooted_class_predicate_name`: a rooted spelling must name a top-level
    /// class the scope knows; an unrooted spelling resolves lexically and then
    /// falls back to its source spelling, as the reference does.
    fn rooted_class_predicate_name(&mut self, argument: NodeId, context: NodeId) -> Option<String> {
        let (bare, rooted) = self.static_class_name(argument)?;
        if rooted {
            return self.class_known(&bare).then_some(bare);
        }
        Some(self.resolve_class_name_lexically(&bare, context))
    }

    /// `lexical_class_name`, shared by `is_a?`, `===` and `case`/`when`.
    fn lexical_class_name(&mut self, node: NodeId) -> Option<String> {
        let (bare, rooted) = self.static_class_name(node)?;
        if rooted {
            return Some(bare);
        }
        Some(self.resolve_class_name_lexically(&bare, node))
    }

    /// Approximate `Module.nesting` resolution through the per-file lexical
    /// scope table. Class bodies are still an S12 evaluator barrier, so in
    /// practice this matters to nested shapes the shadow corpus adds later;
    /// the walk is nevertheless the same longest-prefix-first rule.
    fn resolve_class_name_lexically(&self, bare: &str, context: NodeId) -> String {
        let span = self.ast.get(context).span();
        let mut best: Option<&[String]> = None;
        let mut best_len = usize::MAX;
        for (scope_span, segs) in self.typer.lexical_scopes {
            if scope_span.0 <= span.0 && span.1 <= scope_span.1 {
                let len = scope_span.1 - scope_span.0;
                if len < best_len {
                    best = Some(segs.as_slice());
                    best_len = len;
                }
            }
        }
        if let Some(segs) = best {
            // `Module.nesting` entries are atomic: `class Float::Sub` is one
            // entry, not two. Drop entries from the outside in, but never peel
            // inside one entry.
            for end in (1..=segs.len()).rev() {
                let prefix = segs[..end].join("::");
                let candidate = format!("{prefix}::{bare}");
                if self.class_known(&candidate) {
                    return candidate;
                }
            }
        }
        bare.to_string()
    }

    fn class_known(&self, candidate: &str) -> bool {
        self.typer.index.knows_class(candidate)
            || self.typer.index.knows_qualified_class(candidate)
            || self.typer.source.knows_discovered_class(candidate)
    }

    fn type_of_node(&mut self, node: NodeId, scope: &Scope) -> TypeId {
        type_of_in_scope(self.ast, self.typer, node, scope, self.interner)
    }

    fn union_members(&mut self, members: Vec<TypeId>) -> TypeId {
        let mut iter = members.into_iter();
        let Some(first) = iter.next() else {
            return self.interner.bottom();
        };
        iter.fold(first, |acc, member| {
            combinator_union(self.interner, acc, member)
        })
    }

    fn constant_class_name(&self, ty: TypeId) -> Option<&'static str> {
        self.typer.index.class_name_of(self.interner, ty)
    }

    fn nominal_class_name(&self, ty: TypeId) -> Option<String> {
        let Type::Nominal { class, .. } = self.interner.get(ty) else {
            return None;
        };
        self.class_name_for_id(*class)
    }

    fn class_name_for_id(&self, class: rigor_types::ClassId) -> Option<String> {
        self.typer
            .index
            .class_name_for_id(class)
            .map(str::to_string)
            .or_else(|| {
                self.typer
                    .source
                    .class_name_for_id(class)
                    .map(str::to_string)
            })
    }

    fn nominal_or_untyped(&mut self, class_name: &str) -> TypeId {
        let class = self
            .typer
            .index
            .class_id(class_name)
            .or_else(|| self.typer.source.class_id(class_name));
        match class {
            Some(class) => self.interner.intern(Type::Nominal {
                class,
                args: vec![],
            }),
            None => self.interner.untyped(),
        }
    }

    fn falsey_nominal_type(&self, ty: TypeId) -> bool {
        matches!(
            self.nominal_class_name(ty).as_deref(),
            Some("NilClass" | "FalseClass")
        )
    }

    fn regexp_literal(&self, node: NodeId) -> bool {
        matches!(self.ast.get(node), Node::RegexpLit { .. })
    }

    fn integer_rooted_type(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) | Type::IntegerRange { .. } => true,
            Type::Nominal { args, .. } => {
                args.is_empty() && self.nominal_class_name(ty).as_deref() == Some("Integer")
            }
            Type::Union(members) => members
                .clone()
                .iter()
                .all(|&member| self.integer_rooted_type(member)),
            _ => false,
        }
    }

    fn case_equality_target_class(&mut self, receiver: NodeId) -> Option<String> {
        self.when_condition_class(receiver)
            .filter(|class| class == "Numeric" || class == "String")
    }

    /// `regexp_case_equality_type`: keep members that can convert with
    /// `to_str`, Dynamic members, and the String/Symbol parts of every other
    /// member. The no-match edge is the caller's unchanged entry type.
    fn regexp_case_equality_type(&mut self, current: TypeId) -> TypeId {
        let members = match self.interner.get(current).clone() {
            Type::Union(members) => members,
            _ => vec![current],
        };
        let narrowed = members
            .iter()
            .map(|&member| self.regexp_case_equality_member(member))
            .collect();
        self.union_members(narrowed)
    }

    fn regexp_case_equality_member(&mut self, member: TypeId) -> TypeId {
        if matches!(self.interner.get(member), Type::Dynamic(_))
            || self.converts_with_to_str(member)
        {
            return member;
        }
        let string = self.narrow_class(member, "String", false);
        let symbol = self.narrow_class(member, "Symbol", false);
        combinator_union(self.interner, string, symbol)
    }

    fn converts_with_to_str(&self, member: TypeId) -> bool {
        let Some(class) = self
            .typer
            .index
            .class_name_of(self.interner, member)
            .map(str::to_string)
            .or_else(|| self.nominal_class_name(member))
        else {
            return false;
        };
        // `class_lacks_method?` answers false for a class no signature
        // declares, so the reference keeps the member whole. Do that first:
        // `class_has_method`'s negative is only evidence for a known surface.
        if !self.class_known(&class) {
            return true;
        }
        // Object/BasicObject are open surfaces, and the modules already in
        // String/Symbol ancestry are read as their String/Symbol parts rather
        // than kept whole (`converts_with_to_str?`, narrowing.rb:3019).
        if matches!(class.as_str(), "Object" | "BasicObject") {
            return false;
        }
        if self.is_module(&class) {
            if self
                .typer
                .source
                .project_declares_method_through_ancestors(self.typer.file_key, &class, "to_str")
                || self.typer.index.class_has_method(&class, "to_str")
            {
                return true;
            }
            // String/Symbol ancestry modules are read as their String and
            // Symbol parts; any other module may be included by the object
            // that matches (`module_declares_to_str?`).
            return !matches!(class.as_str(), "Kernel" | "Comparable");
        }
        if self
            .typer
            .source
            .project_declares_method_through_ancestors(self.typer.file_key, &class, "to_str")
        {
            return true;
        }
        self.typer.index.class_has_method(&class, "to_str")
    }

    fn provably_non_nil_type(&self, ty: TypeId) -> bool {
        match self.interner.get(ty) {
            Type::Constant(Scalar::Nil) => false,
            Type::Constant(_) => true,
            Type::Nominal { .. } => self.nominal_class_name(ty).as_deref() != Some("NilClass"),
            Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Union(members) => members
                .clone()
                .iter()
                .all(|&member| self.provably_non_nil_type(member)),
            _ => false,
        }
    }
}

struct OptionalEdges {
    truthy: Option<Scope>,
    falsey: Option<Scope>,
    supported: bool,
}

#[derive(Clone, Copy)]
enum EdgePolarity {
    Truthy,
    Falsey,
}

#[derive(Clone, Copy)]
struct SlotMask {
    local: bool,
    ivar: bool,
    global: bool,
    constant: bool,
}

impl SlotMask {
    const ALL: Self = Self {
        local: true,
        ivar: true,
        global: true,
        constant: true,
    };
    const GLOBAL_AND_CONSTANT: Self = Self {
        local: false,
        ivar: false,
        global: true,
        constant: true,
    };
    const CLASS_GUARD: Self = Self {
        local: false,
        ivar: true,
        global: true,
        constant: true,
    };
}

/// Whether `narrow_truthy(ty)` is `Bot`: the fact admits no truthy value, so
/// an and-write (`o.r &&= v`) cannot fire on it.
pub(crate) fn narrow_truthy_is_bottom(
    typer: Option<&crate::Typer<'_>>,
    interner: &Interner,
    ty: TypeId,
) -> bool {
    let class_name = |class: rigor_types::ClassId| -> Option<String> {
        let typer = typer?;
        typer
            .index
            .class_name_for_id(class)
            .or_else(|| typer.source.class_name_for_id(class))
            .map(str::to_string)
    };
    match interner.get(ty) {
        Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => true,
        Type::Constant(_) => false,
        Type::Refined { refinement, .. }
            if *refinement == rigor_types::RefinementId::RBS_TRUTHY
                || *refinement == rigor_types::RefinementId::STATIC_TRUTHY =>
        {
            false
        }
        Type::Refined { refinement, .. }
            if *refinement == rigor_types::RefinementId::RBS_FALSEY
                || *refinement == rigor_types::RefinementId::STATIC_FALSEY =>
        {
            true
        }
        Type::Nominal { class, .. } => matches!(
            class_name(*class).as_deref(),
            Some("NilClass" | "FalseClass")
        ),
        Type::Union(members) => members
            .iter()
            .all(|&member| narrow_truthy_is_bottom(typer, interner, member)),
        Type::Bottom => true,
        _ => false,
    }
}

/// `stable_chain_address` as a free helper so the evaluator's shadow
/// expression-type shim can read the same table the analyser writes.
/// Whether `Narrowing.narrow_falsey(ty)` is `Bot`: the fact's type admits no
/// `nil` or `false`, so an or-write (`o.r ||= v`) cannot fire on it. Mirrors
/// the method's match exactly; the class-name lookup needs the typer.
pub(crate) fn narrow_falsey_is_bottom(
    typer: Option<&crate::Typer<'_>>,
    interner: &Interner,
    ty: TypeId,
) -> bool {
    let class_name = |class: rigor_types::ClassId| -> Option<String> {
        let typer = typer?;
        typer
            .index
            .class_name_for_id(class)
            .or_else(|| typer.source.class_name_for_id(class))
            .map(str::to_string)
    };
    match interner.get(ty) {
        Type::Constant(Scalar::Nil) | Type::Constant(Scalar::Bool(false)) => false,
        Type::Constant(_) => true,
        Type::Refined { refinement, .. }
            if *refinement == rigor_types::RefinementId::RBS_TRUTHY
                || *refinement == rigor_types::RefinementId::STATIC_TRUTHY =>
        {
            true
        }
        Type::Refined { refinement, .. }
            if *refinement == rigor_types::RefinementId::RBS_FALSEY
                || *refinement == rigor_types::RefinementId::STATIC_FALSEY =>
        {
            false
        }
        Type::Nominal { class, .. } => !matches!(
            class_name(*class).as_deref(),
            Some("NilClass" | "FalseClass")
        ),
        Type::Union(members) => members
            .iter()
            .all(|&member| narrow_falsey_is_bottom(typer, interner, member)),
        Type::Singleton(_) | Type::Tuple(_) | Type::HashShape(_, _) | Type::Bottom => true,
        _ => false,
    }
}

pub(crate) fn stable_chain_address(
    ast: &LoweredAst,
    chain: NodeId,
) -> Option<(ChainReceiverKind, String, String)> {
    let Node::Call {
        receiver: Some(root),
        method,
        args,
        block_body,
        block_span,
        ..
    } = ast.get(chain).clone()
    else {
        return None;
    };
    if !args.is_empty() || block_span.is_some() || !block_body.is_empty() {
        return None;
    }
    match ast.get(root) {
        _ if ast.paren_unwrapped(root) => None,
        Node::LocalVariableRead { name, .. } => {
            Some((ChainReceiverKind::Local, name.clone(), method))
        }
        Node::VariableRead { name, .. }
            if name.starts_with('@') && !name.starts_with("@@") =>
        {
            Some((ChainReceiverKind::Ivar, name.clone(), method))
        }
        _ => None,
    }
}

/// The reference `constant_key` spelling for a static constant read. Dynamic
/// bases cannot key the side table; rooted spellings keep their leading `::`.
pub(crate) fn constant_key(ast: &LoweredAst, node: NodeId) -> Option<String> {
    let Node::ConstantRead {
        name,
        dynamic_base,
        rooted,
        ..
    } = ast.get(node)
    else {
        return None;
    };
    if *dynamic_base || name.is_empty() {
        return None;
    }
    Some(if *rooted {
        format!("::{name}")
    } else {
        name.to_string()
    })
}

/// The shadow-scope analogue of `Scope#type_of`. The legacy expression typer
/// still does the ordinary dispatch from a flat env; this wrapper adds the
/// side-table reads S5 writes (constant and stable-chain narrowings, plus
/// sigilled bindings that may not have entered the flat env through a local
/// write path). S6's production readers consume the expressions it types.
pub(crate) fn type_of_in_scope(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    node: NodeId,
    scope: &Scope,
    interner: &mut Interner,
) -> TypeId {
    type_of_in_scope_with_operand_types(ast, typer, node, scope, interner, None)
}

pub(crate) fn type_of_in_scope_with_operand_types(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    node: NodeId,
    scope: &Scope,
    interner: &mut Interner,
    operand_types: Option<&std::collections::HashMap<NodeId, TypeId>>,
) -> TypeId {
    if let Some((kind, receiver, method)) = stable_chain_address(ast, node) {
        if let Some(narrowed) = scope.method_chain_narrowing(kind, &receiver, &method) {
            return narrowed;
        }
    }
    if let Some(key) = constant_key(ast, node) {
        if let Some(narrowed) = scope.constant_narrowing(&key) {
            return narrowed;
        }
    }
    if let Node::VariableRead { name, .. } = ast.get(node) {
        let narrowed = if name.starts_with('@') && !name.starts_with("@@") {
            scope.ivar(name)
        } else if name.starts_with("@@") {
            scope.cvar(name)
        } else if name.starts_with('$') {
            scope.global(name)
        } else {
            None
        };
        if let Some(narrowed) = narrowed {
            return narrowed;
        }
    }
    let env = scope.type_env();
    // The Scope is the flow authority for local freshness: it widens a
    // constant carrier at a modeled mutation and replaces it wholesale at a
    // rebind, unlike the flat file-wide staleness census `type_call` falls
    // back on. Mark the exactness while this env is typed so the fold can
    // trust the pin; the memo keys the bit separately from flat-env answers.
    let prior = typer.scope_flow_exact.replace(true);
    let ty = match operand_types {
        Some(types) if !types.is_empty() => {
            typer.type_of_with_operand_types(ast, node, &env, types, interner)
        }
        _ => typer.type_of(ast, node, &env, interner),
    };
    typer.scope_flow_exact.set(prior);
    if let Some(cause) = typer.optimistic_call_cause(ast, node) {
        scope.record_optimistic_origin(node, cause);
    }
    ty
}

/// Whether `node` contains a write shape whose target names the lowered tree
/// does not expose directly (multi-write targets and unmodeled non-local
/// operator writes). Callers that need exact written-variable sets treat this
/// as a conservative rebind of the slot they are reasoning about.
pub(crate) fn has_opaque_write(ast: &LoweredAst, node: NodeId) -> bool {
    match ast.get(node) {
        Node::MultiWrite { targets, .. } => targets.has_unmodeled_target(),
        Node::UnmodeledWrite { .. } => true,
        shaped => crate::evaluator::children_of(shaped)
            .into_iter()
            .any(|child| has_opaque_write(ast, child)),
    }
}

/// Locals an S13 operand binds in the enclosing scope. Used by the
/// check-env splice to publish writes the evaluator already threaded
/// through a compound-write RHS or an index-write operand.
///
/// Sigilled operator targets are omitted: they stay on the legacy
/// stale-binding widen. Scope barriers (def/class/module bodies, lambda
/// bodies, literal block bodies) are not entered — those writes do not
/// rebind the enclosing scope, and claiming their names would publish the
/// outer binding.
pub(crate) fn check_env_operand_locals(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
        match ast.get(node) {
            Node::LocalVariableWrite { name, value, .. }
            | Node::LocalVariableOpWrite { name, value, .. } => {
                out.insert(name.clone());
                visit(ast, *value, out);
            }
            Node::InstanceVariableWrite { value, .. } | Node::VariableWrite { value, .. } => {
                visit(ast, *value, out);
            }
            Node::UnmodeledWrite {
                names,
                ivar_write,
                ..
            } => {
                // Pattern locals only. The sigilled operator target is not a
                // check-env binder; its value still holds independent locals.
                out.extend(names.iter().cloned());
                if let Some(write) = ivar_write {
                    visit(ast, write.value, out);
                }
            }
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                out.extend(bound.into_iter().map(|(name, _)| name));
                visit(ast, *value, out);
                for &target_expr in target_exprs {
                    visit(ast, target_expr, out);
                }
            }
            Node::Definition { singleton_operand, .. } => {
                if let Some(operand) = singleton_operand {
                    visit(ast, *operand, out);
                }
            }
            Node::ClassDef { .. } | Node::ModuleDef { .. } | Node::Lambda { .. } => {}
            Node::Call {
                receiver,
                args,
                ..
            } => {
                for child in receiver.iter().copied().chain(args.iter().copied()) {
                    visit(ast, child, out);
                }
            }
            shaped => {
                for child in crate::evaluator::children_of(shaped) {
                    visit(ast, child, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, &mut out);
    out
}

/// Variable names written anywhere under `node` (`OperandEffects.written_variables`'s
/// lowered-tree analogue). Used by the evaluator's `ran_edge` overlay veto
/// and by untyped-rejoin's arm-write test; writes in scope barriers are
/// conservatively included, as in S4's operand scan.
pub(crate) fn written_variables(ast: &LoweredAst, node: NodeId) -> HashSet<String> {
    fn visit(ast: &LoweredAst, node: NodeId, out: &mut HashSet<String>) {
        match ast.get(node) {
            Node::LocalVariableWrite { name, value, .. }
            | Node::LocalVariableOpWrite { name, value, .. } => {
                out.insert(name.clone());
                visit(ast, *value, out);
            }
            Node::InstanceVariableWrite { name, value, .. } => {
                out.insert(name.clone());
                visit(ast, *value, out);
            }
            Node::VariableWrite { name, value, .. } => {
                out.insert(name.clone());
                visit(ast, *value, out);
            }
            Node::UnmodeledWrite {
                names, ivar_write, ..
            } => {
                out.extend(names.iter().cloned());
                if let Some(write) = ivar_write {
                    out.insert(write.name.clone());
                }
            }
            Node::MultiWrite {
                targets,
                value,
                target_exprs,
                ..
            } => {
                let mut bound = Vec::new();
                targets.collect_bound_names(&mut bound);
                out.extend(bound.into_iter().map(|(name, _)| name));
                visit(ast, *value, out);
                for &target_expr in target_exprs {
                    visit(ast, target_expr, out);
                }
            }
            shaped => {
                for child in crate::evaluator::children_of(shaped) {
                    visit(ast, child, out);
                }
            }
        }
    }
    let mut out = HashSet::new();
    visit(ast, node, &mut out);
    out
}
