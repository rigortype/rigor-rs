//! Scope helpers the rules share: the per-use-site local env (`ScopedEnv`),
//! span containment, and lexical class-name qualification.

use rigor_infer::Typer;
use std::rc::Rc;
use rigor_parse::{LoweredAst, Node};
use rigor_types::Interner;

/// ADR-35 slice 1: map every `ClassDef`/`ModuleDef` arena id to its FULLY
/// LEXICALLY-QUALIFIED name (`module Outer; module Inner` -> `Inner` maps to
/// `Outer::Inner`), by a recursive walk from the program root tracking the
/// enclosing class/module prefix. This is the SAME qualification the source
/// index's override walk uses, so a subclass and its ancestors key consistently
/// — the zero-FP keystone against last-component name collisions. A declaration
/// whose name is itself a path (`class Foo::Bar`) qualifies head-first.
pub(crate) fn qualified_class_names(ast: &LoweredAst) -> std::collections::HashMap<rigor_parse::NodeId, String> {
    let mut map = std::collections::HashMap::new();
    walk_qualified(ast, ast.root(), &[], &mut map);
    map
}

fn walk_qualified(
    ast: &LoweredAst,
    node: rigor_parse::NodeId,
    prefix: &[String],
    map: &mut std::collections::HashMap<rigor_parse::NodeId, String>,
) {
    match ast.get(node) {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            for &child in body {
                walk_qualified(ast, child, prefix, map);
            }
        }
        Node::ClassDef { name, body, .. } | Node::ModuleDef { name, body, .. } => {
            if name.is_empty() {
                return;
            }
            let qualified = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{}::{}", prefix.join("::"), name)
            };
            let child_prefix: Vec<String> =
                qualified.split("::").map(|s| s.to_string()).collect();
            map.insert(node, qualified);
            for &child in body {
                walk_qualified(ast, child, &child_prefix, map);
            }
        }
        _ => {}
    }
}

/// Whether `inner` is contained within `outer` (`outer.start <= inner.start` and
/// `inner.end <= outer.end`). Half-open byte spans; equal spans count as within.
pub(crate) fn span_within(inner: rigor_parse::Span, outer: rigor_parse::Span) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

/// The file's top-level local env, plus the method-body spans it must NOT reach
/// into.
///
/// The rules walk types every use site against ONE flat env keyed by name, built
/// from the file's TOP-LEVEL writes (`build_toplevel_env` does not descend into
/// `def` bodies). A Ruby method body is an independent local scope, so a name
/// inside a `def` is that def's parameter or its own write — never the top-level
/// local of the same name. Reading the flat env there types the wrong value:
/// rigor-survey `Ruby/data_structures/hash_table/anagram_checker.rb` closes a
/// `s = 'a'` / `t = 'ab'` driver section and then reopens `def is_anagram(s, t)`,
/// and the parameters were typed as those two driver strings — two
/// `call.wrong-arity` and two `call.undefined-method` false positives.
///
/// [`Self::at`] therefore hands a use site inside a method body an EMPTY env.
/// That is a strict loss of information and so cannot add a diagnostic; the
/// bindings it withholds were all wrong. Method-body locals are not typed by
/// this walk at all today (they are absent from the flat env), so nothing that
/// used to fire correctly stops firing.
///
/// The top-level env widens every local a nested construct rebinds
/// (`Typer::build_toplevel_check_env`, rigor-rs#133): the flat binder cannot see
/// a rebind inside an `if`, a loop or a block, nor one on a `next` / `break`
/// path. Widening only ever declines a rule that needs a concrete receiver — but
/// the class-narrowing and collection-shape rules fire ONLY on a `Dynamic`
/// carrier, so for them a widened local would OPEN the gate the stale concrete
/// type closed. They read the unwidened env through [`Self::gate_at`], exactly
/// as before.
/// inside any method body.
///
/// At file scope [`Self::at`] replays the recorded rebinds/mutations in
/// evaluation order up to the site (`Typer::check_env_at`, rigor-rs#136 — the
/// port of the reference's per-node scope index): an operand typed earlier
/// than a same-statement `local.<mutator>` call or rebind still reads the
/// binding it saw, while a later operand sees the effect. A site inside a
/// literal block / lambda body reads the env at the closure with the body's
/// own rebinds widened (issue #473: never a write later in the file); a site
/// inside a class / module body keeps the flat env.
///
/// rigor-rs#137 (upstream rigor#1245) then shadows whichever env the site
/// resolved: a block or lambda is a LEXICAL boundary — a local the literal
/// closure BINDS (every parameter form, a `;` block-local, a name first
/// assigned in the body) reads `Dynamic[top]` at any use site inside the
/// body, never the outer local of the same name it shadows
/// (`show([1, 2].map { |o| o + 1 })` must not type `o` as the outer
/// `{x: 1}`). The reference computes this from the scope index — an
/// unentered closure's fallback scope shadows every `locals` name to
/// `untyped`, and an entered block binds the real parameter types.
/// `Dynamic[top]` is the port's uniform FP-safe floor for both: the
/// value-position rows land exactly on the reference (silent), and in-place
/// rows decline where the reference would fire on the parameter's element
/// type. Membership is STRUCTURAL (`closure_shadow_scopes`, the #166 heredoc
/// lesson), not span containment.
///
/// rigor-rs#493 adds the unentered-closure half of the same scope index: a
/// `super` / forwarding-`super` block, or a lambda in a never-evaluated
/// operand, rebinds every enclosing local it writes to `Dynamic[top]`
/// (`closure_scope`). Those names are not closure locals, but the use-site
/// floor is the same, so their structural scopes ride the same table
/// (`closure_widened_scopes`).
pub(crate) struct ScopedEnv {
    flow: rigor_infer::CheckFlow,
    gate_top: rigor_infer::TypeEnv,
    empty: rigor_infer::TypeEnv,
    method_bodies: Vec<rigor_parse::Span>,
    /// `(body descendant ids, shadowed names)` per literal block/lambda and
    /// per unentered closure's recovered children.
    closures: Vec<(std::collections::HashSet<rigor_parse::NodeId>, Vec<String>)>,
    /// Every local a `when` test writes ([`case_condition_writes`]).
    case_condition_writes: Vec<CaseConditionWrite>,
    untyped: rigor_types::TypeId,
}

impl ScopedEnv {
    pub(crate) fn build(typer: &Typer, ast: &LoweredAst, interner: &mut Interner) -> Self {
        let method_bodies = rigor_infer::method_body_spans(ast);
        let mut closures = rigor_infer::closure_shadow_scopes(ast);
        closures.extend(rigor_infer::closure_widened_scopes(ast));
        ScopedEnv {
            flow: typer.build_toplevel_check_flow(ast, interner),
            gate_top: typer.build_toplevel_env(ast, interner),
            empty: rigor_infer::TypeEnv::new(),
            case_condition_writes: case_condition_writes(ast, &method_bodies),
            method_bodies,
            closures,
            untyped: interner.untyped(),
        }
    }

    /// The check-flow authority the caller already built. Snapshot passes
    /// being transitioned to Scope use it to read the same evaluator walk as
    /// the use-site env instead of evaluating the file again.
    pub(crate) fn check_flow(&self) -> &rigor_infer::CheckFlow {
        &self.flow
    }

    /// The locals a `when` test wrote before `site`, in `site`'s local scope
    /// and not since rebound ([`case_condition_writes`], upstream
    /// #1484/#1961/#2036): the port reads each as `Dynamic[top]`.
    pub(crate) fn case_widened_names(&self, site: rigor_parse::Span) -> Vec<&str> {
        if self.case_condition_writes.is_empty() {
            return Vec::new();
        }
        let def = self
            .method_bodies
            .iter()
            .filter(|d| span_within(site, **d))
            .min_by_key(|d| d.1 - d.0)
            .copied();
        self.case_condition_writes
            .iter()
            .filter(|w| {
                site.0 >= w.write_end
                    && w.def == def
                    && !w.cuts.iter().any(|&(from, to)| from <= site.0 && site.0 < to)
            })
            .map(|w| w.name.as_str())
            .collect()
    }

    /// The env a use site at `site` (node `id`) may read: the entered-scope
    /// env at file scope — `Typer::check_env_at` replays this statement's
    /// recorded rebinds/mutations in evaluation order up to the site
    /// (rigor-rs#136); a site inside a block/lambda body reads the env at
    /// the closure (issue #473), one inside a `class`/`module` body keeps
    /// the flat env, and one inside any method body an empty env. On top of whichever env the site resolves, a site
    /// inside a literal block/lambda body reads every name the enclosing
    /// closures bind as `Dynamic[top]` (the `Self::closures` shadow set,
    /// rigor-rs#137). `Cow` so an unshadowed site borrows the resolved env
    /// without a clone.
    pub(crate) fn at<'a>(
        &'a self,
        ast: &LoweredAst,
        typer: &Typer,
        site: rigor_parse::Span,
        id: rigor_parse::NodeId,
        interner: &mut Interner,
    ) -> std::borrow::Cow<'a, rigor_infer::TypeEnv> {
        use std::borrow::Cow;
        if let Some(overlay) = self.flow.entered_closure_env(site) {
            let mut env = typer.check_env_at(ast, &self.flow, site, interner).into_owned();
            for (name, ty) in overlay {
                env.insert(name, ty);
            }
            return Cow::Owned(env);
        }
        if self.in_method_body(site) {
            // S12 (#1154) serves the evaluator's def-body locals; S11c's
            // mutation-content splice is the fallback when that switch is
            // off. Innermost-def discipline: a name a different method of
            // the file mutates belongs to that method's local scope.
            let def = self
                .method_bodies
                .iter()
                .copied()
                .filter(|d| span_within(site, *d))
                .min_by_key(|d| d.1 - d.0);
            if let Some(mut env) = self.flow.method_body_env(site, def, interner) {
                for name in self.case_widened_names(site) {
                    env.insert(Rc::from(name), self.untyped);
                }
                return Cow::Owned(self.shadow_closures(id, env));
            }
            return Cow::Owned(self.shadow_closures(id, self.empty.clone()));
        }
        let env = typer.check_env_at(ast, &self.flow, site, interner);
        let mut shadowed: Option<rigor_infer::TypeEnv> = None;
        for name in self.case_widened_names(site) {
            if env.contains_key(name) {
                shadowed
                    .get_or_insert_with(|| env.as_ref().clone())
                    .insert(Rc::from(name), self.untyped);
            }
        }
        for (descendants, bound) in &self.closures {
            if !descendants.contains(&id) {
                continue;
            }
            for name in bound {
                if env.contains_key(name.as_str()) {
                    shadowed
                        .get_or_insert_with(|| env.as_ref().clone())
                        .insert(Rc::from(name.as_str()), self.untyped);
                }
            }
        }
        match shadowed {
            Some(env) => Cow::Owned(env),
            None => env,
        }
    }

    /// [`Self::at`] for the `Dynamic`-only gates of the class-narrowing and
    /// collection-shape rules: the unwidened top-level env. Deliberately NOT
    /// closure-shadowed: the snapshot passes that mint those candidates record
    /// their facts against the outer bindings (the class-narrowing descent
    /// keeps them — shadowing there would narrow an untyped param past a
    /// guard the reference's concrete element type renders disjoint), so the
    /// gate must read the same env the facts were computed on. Declines are
    /// the safe side of a shadowed name either way.
    pub(crate) fn gate_at(&self, span: rigor_parse::Span) -> &rigor_infer::TypeEnv {
        if self.in_method_body(span) {
            &self.empty
        } else {
            &self.gate_top
        }
    }

    fn in_method_body(&self, span: rigor_parse::Span) -> bool {
        self.method_bodies.iter().any(|d| span_within(span, *d))
    }

    /// rigor-rs#137: names a literal closure binds read `Dynamic[top]` inside
    /// it when the evaluator did not enter that body (a `super` block, an
    /// unentered operand). Entered bodies already bound those names on Scope.
    fn shadow_closures(
        &self,
        id: rigor_parse::NodeId,
        mut env: rigor_infer::TypeEnv,
    ) -> rigor_infer::TypeEnv {
        for (descendants, bound) in &self.closures {
            if !descendants.contains(&id) {
                continue;
            }
            for name in bound {
                if env.contains_key(name.as_str()) {
                    env.insert(Rc::from(name.as_str()), self.untyped);
                }
            }
        }
        env
    }
}

/// One local a `when` test writes ([`case_condition_writes`]).
struct CaseConditionWrite {
    name: String,
    /// The write's end offset: sites from here on read the local widened.
    write_end: usize,
    /// The innermost method body holding the write, if any — a site in a
    /// different local scope reads a different local.
    def: Option<rigor_parse::Span>,
    /// `[from, to)` offset ranges where a later unconditional rebind of the
    /// local, a direct statement of a statement list holding the `case`,
    /// restored a binding the port types soundly.
    cuts: Vec<(usize, usize)>,
}

/// Upstream v0.4.4 (#1484/#1961) and v0.4.5 (#2036): a `when` test that writes
/// a local is code the reference runs. v0.4.4 read such a local `Dynamic[top]`
/// from the write on inside a `case` the statement evaluator does not enter
/// (`propagate_subject_case`'s `widen_condition_writes`); v0.4.5
/// (`statement_evaluator.rb` `subject_when_scopes` / `run_when_test`) also
/// evaluates the test in an ENTERED `case`, so its write binds — in the
/// clause's body, every later clause, the `else` and after the `case` — and a
/// subject it rebinds is narrowed by no later clause. The port's flat env
/// drops the write, so it reads the stale pre-`case` binding. This lists every
/// local any `when` test writes, in any `case`; [`ScopedEnv::at`] reads each
/// as `Dynamic[top]` from the write on (the decline side), until a later
/// direct rebind in a statement list holding the `case` that does not read
/// the local itself.
fn case_condition_writes(ast: &LoweredAst, method_bodies: &[rigor_parse::Span]) -> Vec<CaseConditionWrite> {
    use rigor_parse::Span;
    // (case span, condition span) for every `when` test.
    let mut conditions: Vec<(Span, Span)> = Vec::new();
    for (_, node) in ast.iter() {
        let Node::Case { branches, span, .. } = node else { continue };
        for &b in branches {
            if let Node::When { conditions: conds, .. } = ast.get(b) {
                conditions.extend(conds.iter().map(|&c| (*span, ast.get(c).span())));
            }
        }
    }
    if conditions.is_empty() {
        return Vec::new();
    }
    let innermost_def = |s: Span| {
        method_bodies
            .iter()
            .filter(|d| span_within(s, **d))
            .min_by_key(|d| d.1 - d.0)
            .copied()
    };
    let mut writes: Vec<(Span, Span, String)> = Vec::new();
    for (_, node) in ast.iter() {
        let mut names: Vec<(String, Span)> = Vec::new();
        match node {
            Node::LocalVariableWrite { name, span, .. }
            | Node::LocalVariableOpWrite { name, span, .. } => names.push((name.clone(), *span)),
            Node::MultiWrite { targets, span, .. } => {
                names.extend(targets.bound_names().into_iter().map(|(n, _)| (n, *span)));
            }
            Node::UnmodeledWrite { names: ns, span, .. } => {
                names.extend(ns.iter().map(|n| (n.clone(), *span)));
            }
            _ => continue,
        }
        for (name, wspan) in names {
            for (case, cond) in &conditions {
                if span_within(wspan, *cond) {
                    writes.push((*case, wspan, name.clone()));
                }
            }
        }
    }
    if writes.is_empty() {
        return Vec::new();
    }
    let lists = statement_lists(ast);
    writes
        .into_iter()
        .map(|(case, wspan, name)| {
            let mut cuts = Vec::new();
            for list in &lists {
                let Some(at) = list.iter().position(|&s| span_within(case, ast.get(s).span())) else {
                    continue;
                };
                let Some(&last) = list.last() else { continue };
                let end = ast.get(last).span().1;
                let rebind = list[at + 1..].iter().find(|&&s| match ast.get(s) {
                    Node::LocalVariableWrite { name: n, value, .. } if *n == name => {
                        let vspan = ast.get(*value).span();
                        !ast.iter().any(|(_, r)| {
                            matches!(r, Node::LocalVariableRead { name: rn, span }
                                if *rn == name && span_within(*span, vspan))
                        })
                    }
                    _ => false,
                });
                if let Some(&s) = rebind {
                    cuts.push((ast.get(s).span().1, end));
                }
            }
            CaseConditionWrite { def: innermost_def(wspan), write_end: wspan.1, cuts, name }
        })
        .collect()
}

/// Every statement list a `case` can sit in as (part of) a direct statement:
/// the program, sequences, `if` arms, `when`/`else` bodies, loop, class,
/// module and method bodies, literal block bodies and `begin` bodies. A list
/// this misses only drops a cut, which widens more (the decline side).
fn statement_lists(ast: &LoweredAst) -> Vec<Vec<rigor_parse::NodeId>> {
    let mut out: Vec<Vec<rigor_parse::NodeId>> = Vec::new();
    for (_, node) in ast.iter() {
        match node {
            Node::Program { body, .. }
            | Node::Statements { body, kind: rigor_parse::StatementsKind::Sequence, .. }
            | Node::When { body, .. }
            | Node::Loop { body, .. }
            | Node::ClassDef { body, .. }
            | Node::ModuleDef { body, .. } => out.push(body.clone()),
            Node::If { then_body, else_body, .. } => {
                out.push(then_body.clone());
                out.push(else_body.clone());
            }
            Node::Case { else_body, .. } => out.push(else_body.clone()),
            Node::Call { block_body, .. } => out.push(block_body.clone()),
            Node::BeginRescue { main_body, ensure_body, clauses, .. } => {
                out.push(main_body.clone());
                out.push(ensure_body.clone());
                out.extend(clauses.iter().map(|c| c.body.clone()));
            }
            _ => {}
        }
    }
    out.retain(|l| !l.is_empty());
    out
}
