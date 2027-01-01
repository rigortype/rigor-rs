//! Port of `Rigor::Scope#at_raise_edge` / `#at_raise_edge_facts` at v0.5.1
//! (`lib/rigor/scope/raise_edge.rb`, ADR-139 R2 / upstream #3992).
//!
//! A binding every source holds as the identical object keeps it; any other
//! name reads `Dynamic[top]`. Identity in the port is `(TypeId, WriteStamp)` —
//! never `TypeId` alone (plan I1). Facts survive on the same identity test,
//! with block-view abstention; marks fold by `Scope::join`'s own rules.

use std::collections::BTreeSet;

use imbl::{HashMap as ImblMap, HashSet as ImblSet, Vector};

use rigor_types::{Interner, TypeId};

use super::*;
use crate::raise_sources::{
    BindingField, Collector, FactTable, RaiseView, VarKind,
};

impl Collector {
    /// The names of the binding table `field` that some source binds to
    /// another object than the body's entry does, or that only one of the two
    /// binds. Deterministic name order.
    pub(crate) fn moved_names(&self, field: BindingField) -> Vec<Name> {
        let table = binding_table(&self.entry, field);
        let table_stamps = binding_stamps(&self.entry, field);
        let mut moved: BTreeSet<Name> = BTreeSet::new();
        let mut seen_table = table;
        let mut seen_stamps = table_stamps;
        for (index, scope) in self.scopes.iter().enumerate() {
            let bound = binding_table(scope, field);
            let bound_stamps = binding_stamps(scope, field);
            if bound.ptr_eq(seen_table) && bound_stamps.ptr_eq(seen_stamps) {
                continue;
            }
            if bound.ptr_eq(table) && bound_stamps.ptr_eq(table_stamps) {
                continue;
            }
            let view = self.views[index].as_ref();
            if view.is_none() {
                seen_table = bound;
                seen_stamps = bound_stamps;
            }
            let kind = field.var_kind();
            for (name, &ty) in bound.iter() {
                let identical = table.get(name) == Some(&ty)
                    && table_stamps.get(name).is_some()
                    && table_stamps.get(name) == bound_stamps.get(name);
                if !identical && !self.silent(kind, name, scope, view) {
                    moved.insert(name.clone());
                }
            }
            for name in table.keys() {
                if !bound.contains_key(name) && !self.silent(kind, name, scope, view) {
                    moved.insert(name.clone());
                }
            }
        }
        moved.into_iter().collect()
    }

    /// Whether every source that does not abstain on the indexed fact `key`
    /// holds the identical `(type, stamp)` object.
    pub(crate) fn fact_identical_indexed(
        &self,
        key: &IndexedKey,
        ty: TypeId,
        stamp: Option<WriteStamp>,
        typer: Option<&crate::Typer<'_>>,
        interner: &Interner,
    ) -> bool {
        let (kind, name) = match &key.receiver {
            Var::Local(name) => (ChainReceiverKind::Local, name.clone()),
            Var::Ivar(name) => (ChainReceiverKind::Ivar, name.clone()),
            _ => return false,
        };
        for (scope, view) in self.sources() {
            if self.abstains(
                scope,
                view,
                kind,
                &name,
                None,
                FactTable::Indexed,
                ty,
                typer,
                interner,
            ) {
                continue;
            }
            let holds = stamp.is_some()
                && scope.fields.indexed_narrowings.get(key) == Some(&ty)
                && scope.fields.indexed_narrowing_stamps.get(key) == stamp.as_ref();
            if !holds {
                return false;
            }
        }
        true
    }

    /// Whether every source that does not abstain on the chain fact `key`
    /// holds the identical `(type, stamp)` object.
    pub(crate) fn fact_identical_chain(
        &self,
        key: &ChainKey,
        ty: TypeId,
        stamp: Option<WriteStamp>,
        typer: Option<&crate::Typer<'_>>,
        interner: &Interner,
    ) -> bool {
        let (kind, name) = match &key.receiver {
            Var::Local(name) => (ChainReceiverKind::Local, name.clone()),
            Var::Ivar(name) => (ChainReceiverKind::Ivar, name.clone()),
            _ => return false,
        };
        for (scope, view) in self.sources() {
            if self.abstains(
                scope,
                view,
                kind,
                &name,
                Some(&key.method),
                FactTable::Chain,
                ty,
                typer,
                interner,
            ) {
                continue;
            }
            let holds = stamp.is_some()
                && scope.fields.method_chain_narrowings.get(key) == Some(&ty)
                && scope.fields.method_chain_narrowing_stamps.get(key) == stamp.as_ref();
            if !holds {
                return false;
            }
        }
        true
    }
}

fn binding_table(scope: &Scope, field: BindingField) -> &Bindings {
    match field {
        BindingField::Locals => &scope.fields.locals,
        BindingField::Ivars => &scope.fields.ivars,
        BindingField::Cvars => &scope.fields.cvars,
        BindingField::Globals => &scope.fields.globals,
    }
}

fn binding_stamps(scope: &Scope, field: BindingField) -> &StampMap {
    match field {
        BindingField::Locals => &scope.fields.local_stamps,
        BindingField::Ivars => &scope.fields.ivar_stamps,
        BindingField::Cvars => &scope.fields.cvar_stamps,
        BindingField::Globals => &scope.fields.global_stamps,
    }
}

fn var_kind(var: &Var) -> VarKind {
    match var {
        Var::Local(_) => VarKind::Local,
        Var::Ivar(_) => VarKind::Ivar,
        Var::Cvar(_) => VarKind::Cvar,
        Var::Global(_) => VarKind::Global,
    }
}

fn var_name(var: &Var) -> &Name {
    match var {
        Var::Local(name) | Var::Ivar(name) | Var::Cvar(name) | Var::Global(name) => name,
    }
}

impl Scope {
    /// `Scope#at_raise_edge` (`raise_edge.rb:29`): this scope with the marks
    /// folded, every moved binding of the raise-edge binding tables floored to
    /// `Dynamic[top]`, and the facts filtered.
    pub(crate) fn at_raise_edge(
        &self,
        sources: &Collector,
        retried: bool,
        typer: Option<&crate::Typer<'_>>,
        interner: &mut Interner,
    ) -> Self {
        let mut floored = self.fold_raise_marks(sources, interner);
        for field in [
            BindingField::Locals,
            BindingField::Ivars,
            BindingField::Cvars,
            BindingField::Globals,
        ] {
            if retried && matches!(field, BindingField::Locals | BindingField::Ivars) {
                continue;
            }
            for name in sources.moved_names(field) {
                floored = floored.floor_raised_binding(field, &name, interner);
            }
        }
        floored.at_raise_edge_facts(sources, typer, interner)
    }

    /// The fact half of `at_raise_edge`: bindings and marks stay as they are,
    /// each fact some source does not hold is absent.
    pub(crate) fn at_raise_edge_facts(
        &self,
        sources: &Collector,
        typer: Option<&crate::Typer<'_>>,
        interner: &mut Interner,
    ) -> Self {
        let untyped = interner.untyped();
        let kept = self
            .keep_raised_constants(sources)
            .keep_raised_indexed(sources, typer, interner)
            .keep_raised_chains(sources, typer, interner)
            .keep_raised_extra_facts(sources, typer, interner, untyped);
        kept.keep_raised_sets(sources)
    }

    fn floor_raised_binding(&self, field: BindingField, name: &Name, interner: &mut Interner) -> Self {
        let floor = interner.untyped();
        match field {
            BindingField::Locals => self.with_local(name, floor),
            BindingField::Ivars => self.with_ivar(name, floor).without_ivar_guard(name),
            BindingField::Cvars => self.with_cvar(name, floor),
            BindingField::Globals => self.with_global(name, floor),
        }
    }

    fn keep_raised_constants(&self, sources: &Collector) -> Self {
        let mut keys: Vec<Name> = self.fields.constant_narrowings.keys().cloned().collect();
        keys.sort();
        let mut acc = self.clone();
        for key in keys {
            let ty = *self.fields.constant_narrowings.get(&key).unwrap();
            let stamp = self.fields.constant_narrowing_stamps.get(&key);
            let guard = GuardKey::Constant(key.clone());
            let record = self.fields.guard_records.get(&guard).copied();
            let record_stamp = self.fields.guard_record_stamps.get(&guard).copied();
            let held = sources.sources().all(|(source, _)| {
                let type_identical = stamp.is_some()
                    && source.fields.constant_narrowings.get(&key) == Some(&ty)
                    && source.fields.constant_narrowing_stamps.get(&key) == stamp;
                let guard_identical = record.is_some()
                    && record_stamp.is_some()
                    && source.fields.guard_records.get(&guard).copied() == record
                    && source.fields.guard_record_stamps.get(&guard).copied() == record_stamp;
                type_identical || guard_identical
            });
            if !held {
                acc = acc.without_constant_narrowing(&key);
            }
        }
        acc
    }

    fn keep_raised_indexed(
        &self,
        sources: &Collector,
        typer: Option<&crate::Typer<'_>>,
        interner: &Interner,
    ) -> Self {
        if self.fields.indexed_narrowings.is_empty() {
            return self.clone();
        }
        let mut acc = self.clone();
        let keys: Vec<IndexedKey> = self.fields.indexed_narrowings.keys().cloned().collect();
        for key in keys {
            let ty = *self.fields.indexed_narrowings.get(&key).unwrap();
            let stamp = self.fields.indexed_narrowing_stamps.get(&key).copied();
            if !sources.fact_identical_indexed(&key, ty, stamp, typer, interner) {
                let mut fields = (*acc.fields).clone();
                fields.indexed_narrowings.remove(&key);
                fields.indexed_narrowing_stamps.remove(&key);
                acc = Self {
                    interner_uid: acc.interner_uid,
                    fields: std::rc::Rc::new(fields),
                };
            }
        }
        acc
    }

    fn keep_raised_chains(
        &self,
        sources: &Collector,
        typer: Option<&crate::Typer<'_>>,
        interner: &Interner,
    ) -> Self {
        if self.fields.method_chain_narrowings.is_empty() {
            return self.clone();
        }
        let mut acc = self.clone();
        let keys: Vec<ChainKey> = self.fields.method_chain_narrowings.keys().cloned().collect();
        for key in keys {
            let ty = *self.fields.method_chain_narrowings.get(&key).unwrap();
            let stamp = self.fields.method_chain_narrowing_stamps.get(&key).copied();
            if !sources.fact_identical_chain(&key, ty, stamp, typer, interner) {
                let mut fields = (*acc.fields).clone();
                fields.method_chain_narrowings.remove(&key);
                fields.method_chain_narrowing_stamps.remove(&key);
                acc = Self {
                    interner_uid: acc.interner_uid,
                    fields: std::rc::Rc::new(fields),
                };
            }
        }
        acc
    }

    /// Port-internal fact fields (no upstream counterpart): the class /
    /// collection facts fold on the same presence-and-value test, with the
    /// block view's abstention for a shadowed local or an untouched chain.
    fn keep_raised_extra_facts(
        &self,
        sources: &Collector,
        _typer: Option<&crate::Typer<'_>>,
        _interner: &Interner,
        _untyped: TypeId,
    ) -> Self {
        let mut fields = (*self.fields).clone();
        let mut changed = false;

        // `chain_class_narrowings`: the port-internal mirror of the same
        // guard fact as `method_chain_narrowings`. It survives exactly when
        // the method-chain narrowing survived (`keep_raised_chains`, with the
        // block-view abstention): the reference derives class dispatch from
        // the chain narrowing, and the evaluator drops the mirror from a
        // block's entry (`without_narrowed_class_facts_and_chains`) without
        // dropping the chain narrowing itself.
        let chain_keys: Vec<ChainKey> = fields.chain_class_narrowings.keys().cloned().collect();
        for key in chain_keys {
            if !self.fields.method_chain_narrowings.contains_key(&key) {
                fields.chain_class_narrowings.remove(&key);
                changed = true;
            }
        }

        // `class_narrowings` / `class_assertions` / `collection_classes`:
        // local-keyed facts, silent on a shadowing block local.
        let class_keys: Vec<Name> = fields.class_narrowings.keys().cloned().collect();
        for name in class_keys {
            let class = fields.class_narrowings.get(&name).cloned().unwrap();
            let held = sources.sources().all(|(source, view)| {
                sources.silent(VarKind::Local, &name, source, view)
                    || source.fields.class_narrowings.get(&name) == Some(&class)
            });
            if !held {
                fields.class_narrowings.remove(&name);
                changed = true;
            }
        }
        let assertion_keys: Vec<Name> = fields.class_assertions.keys().cloned().collect();
        for name in assertion_keys {
            let class = fields.class_assertions.get(&name).cloned().unwrap();
            let held = sources.sources().all(|(source, view)| {
                sources.silent(VarKind::Local, &name, source, view)
                    || source.fields.class_assertions.get(&name) == Some(&class)
            });
            if !held {
                fields.class_assertions.remove(&name);
                changed = true;
            }
        }
        let collection_keys: Vec<Name> = fields.collection_classes.keys().cloned().collect();
        for name in collection_keys {
            let class = fields.collection_classes.get(&name).copied().unwrap();
            let held = sources.sources().all(|(source, view)| {
                sources.silent(VarKind::Local, &name, source, view)
                    || source.fields.collection_classes.get(&name) == Some(&class)
            });
            if !held {
                fields.collection_classes.remove(&name);
                changed = true;
            }
        }
        if changed {
            Self {
                interner_uid: self.interner_uid,
                fields: std::rc::Rc::new(fields),
            }
        } else {
            self.clone()
        }
    }

    fn keep_raised_sets(&self, sources: &Collector) -> Self {
        let facts: Vec<std::rc::Rc<Fact>> = self
            .fields
            .fact_store
            .iter()
            .filter(|fact| {
                sources.sources().all(|(source, view)| {
                    source.fields.fact_store.ptr_eq(&self.fields.fact_store)
                        || source.fields.fact_store.contains(fact)
                        || fact.targets.iter().any(|target| match target {
                            FactTarget::Variable(var) => {
                                sources.silent(var_kind(var), var_name(var), source, view)
                            }
                            FactTarget::Named { kind, name } => {
                                let kind = match kind.as_ref() {
                                    "local" => VarKind::Local,
                                    "ivar" => VarKind::Ivar,
                                    _ => return false,
                                };
                                sources.silent(kind, name, source, view)
                            }
                        })
                })
            })
            .cloned()
            .collect();
        let mut guards: ImblMap<BotGuardKey, Vector<Name>> = ImblMap::new();
        for (key, names) in self.fields.bot_guard_classes.iter() {
            let held = sources.sources().all(|(source, view)| {
                source.fields.bot_guard_classes.get(key) == Some(names)
                    || match key {
                        BotGuardKey::Local(name) => {
                            sources.silent(VarKind::Local, name, source, view)
                        }
                        BotGuardKey::Guard(GuardKey::Ivar(name)) => {
                            sources.silent(VarKind::Ivar, name, source, view)
                        }
                        BotGuardKey::Guard(GuardKey::Global(name)) => {
                            sources.silent(VarKind::Global, name, source, view)
                        }
                        BotGuardKey::Guard(GuardKey::Constant(name)) => {
                            sources.silent(VarKind::Cvar, name, source, view)
                        }
                    }
            });
            if held {
                guards.insert(key.clone(), names.clone());
            }
        }
        let mut safe = self.fields.struct_fold_safe_locals.clone();
        for (source, _) in sources.sources() {
            let theirs = &source.fields.struct_fold_safe_locals;
            if theirs.ptr_eq(&safe) {
                continue;
            }
            safe = intersect_set(&safe, theirs);
        }
        if facts.len() == self.fields.fact_store.len()
            && guards.len() == self.fields.bot_guard_classes.len()
            && safe.len() == self.fields.struct_fold_safe_locals.len()
        {
            return self.clone();
        }
        let mut fields = (*self.fields).clone();
        fields.fact_store = facts.into_iter().collect();
        fields.bot_guard_classes = guards;
        fields.struct_fold_safe_locals = safe;
        Self {
            interner_uid: self.interner_uid,
            fields: std::rc::Rc::new(fields),
        }
    }

    fn fold_raise_marks(&self, sources: &Collector, types: &mut Interner) -> Self {
        let mut acc = self.clone();
        for (source, view) in sources.sources() {
            if acc.same_raise_marks(source) {
                continue;
            }
            let hidden = match view {
                Some(view) => source.hiding_raise_marks(&acc, sources, view),
                None => source.clone(),
            };
            acc = acc.join_raise_marks(&hidden, types);
        }
        acc
    }

    fn same_raise_marks(&self, other: &Self) -> bool {
        let a = &self.fields;
        let b = &other.fields;
        a.declaration_sourced_stamp == b.declaration_sourced_stamp
            && a.published_constant_sourced_stamp == b.published_constant_sourced_stamp
            && a.repeated_or_writes_stamp == b.repeated_or_writes_stamp
            && a.optimistic_locals_stamp == b.optimistic_locals_stamp
            && a.optimistic_ivars_stamp == b.optimistic_ivars_stamp
            && a.local_origins_stamp == b.local_origins_stamp
            && a.ivar_origins_stamp == b.ivar_origins_stamp
            && a.guard_records_stamp == b.guard_records_stamp
            && a.construction_facts_stamp == b.construction_facts_stamp
            && a.chain_class_origins == b.chain_class_origins
            && a.chain_class_guards == b.chain_class_guards
            && a.class_narrowing_origins == b.class_narrowing_origins
            && a.widened_class_guards == b.widened_class_guards
            && a.declined == b.declined
            && a.declined_locals == b.declined_locals
    }

    fn join_raise_marks(&self, other: &Self, types: &mut Interner) -> Self {
        let mut fields = (*self.fields).clone();
        let a = &self.fields;
        let b = &other.fields;
        fields.construction_facts = join_construction_facts(&a.construction_facts, &b.construction_facts);
        fields.declaration_sourced = a.declaration_sourced.join(&b.declaration_sourced);
        fields.published_constant_sourced =
            union_set(&a.published_constant_sourced, &b.published_constant_sourced);
        fields.repeated_or_writes = union_set(&a.repeated_or_writes, &b.repeated_or_writes);
        fields.optimistic_locals = join_optimistic_marks(&a.optimistic_locals, &b.optimistic_locals);
        fields.optimistic_ivars = join_optimistic_marks(&a.optimistic_ivars, &b.optimistic_ivars);
        fields.local_origins = if a.local_origins.ptr_eq(&b.local_origins) || b.local_origins.is_empty() {
            a.local_origins.clone()
        } else if a.local_origins.is_empty() {
            b.local_origins.clone()
        } else {
            a.local_origins.clone().union(b.local_origins.clone())
        };
        fields.ivar_origins = if a.ivar_origins.ptr_eq(&b.ivar_origins) || b.ivar_origins.is_empty() {
            a.ivar_origins.clone()
        } else if a.ivar_origins.is_empty() {
            b.ivar_origins.clone()
        } else {
            a.ivar_origins.clone().union(b.ivar_origins.clone())
        };
        let (guard_records, guard_record_stamps) = join_guard_records(
            &a.guard_records,
            &a.guard_record_stamps,
            &b.guard_records,
            &b.guard_record_stamps,
            types,
            |key| match key {
                GuardKey::Ivar(name) => a.ivars.contains_key(name),
                GuardKey::Global(name) => a.globals.contains_key(name),
                GuardKey::Constant(name) => a.constant_narrowings.contains_key(name),
            },
        );
        fields.guard_records = guard_records;
        fields.guard_record_stamps = guard_record_stamps;
        fields.chain_class_origins = intersect_map(&a.chain_class_origins, &b.chain_class_origins, |x, y| {
            Some(if x <= y { *x } else { *y })
        });
        fields.chain_class_guards = intersect_map(&a.chain_class_guards, &b.chain_class_guards, |x, y| {
            Some(if x <= y { *x } else { *y })
        });
        fields.class_narrowing_origins = intersect_map(
            &a.class_narrowing_origins,
            &b.class_narrowing_origins,
            |x, y| Some(union_set(x, y)),
        );
        fields.widened_class_guards = union_set(&a.widened_class_guards, &b.widened_class_guards);
        // The port-internal poison bits are not reference fields: a body
        // call's whole-scope decline does not poison the clause beyond the
        // entry's own state (the reference has no such bit and keeps its
        // clause facts).
        fields.declined = a.declined;
        fields.declined_locals = a.declined_locals.clone();
        fields.declaration_sourced_stamp = joined_stamp(a.declaration_sourced_stamp, b.declaration_sourced_stamp);
        fields.published_constant_sourced_stamp = joined_stamp(a.published_constant_sourced_stamp, b.published_constant_sourced_stamp);
        fields.repeated_or_writes_stamp = joined_stamp(a.repeated_or_writes_stamp, b.repeated_or_writes_stamp);
        fields.optimistic_locals_stamp = joined_stamp(a.optimistic_locals_stamp, b.optimistic_locals_stamp);
        fields.optimistic_ivars_stamp = joined_stamp(a.optimistic_ivars_stamp, b.optimistic_ivars_stamp);
        fields.local_origins_stamp = joined_stamp(a.local_origins_stamp, b.local_origins_stamp);
        fields.ivar_origins_stamp = joined_stamp(a.ivar_origins_stamp, b.ivar_origins_stamp);
        fields.guard_records_stamp = joined_stamp(a.guard_records_stamp, b.guard_records_stamp);
        fields.construction_facts_stamp = joined_stamp(a.construction_facts_stamp, b.construction_facts_stamp);
        Self {
            interner_uid: self.interner_uid,
            fields: std::rc::Rc::new(fields),
        }
    }

    /// This source's marks with those on a name its block says nothing of
    /// replaced by `acc`'s, so the block's own `x` neither marks nor clears
    /// the outer one.
    fn hiding_raise_marks(
        &self,
        acc: &Self,
        sources: &Collector,
        view: &std::rc::Rc<RaiseView>,
    ) -> Self {
        let silent = |kind: VarKind, name: &str| {
            sources.silent(kind, name, self, Some(view))
        };
        let mut fields = (*self.fields).clone();
        let a = &self.fields;
        let b = &acc.fields;
        fields.construction_facts = hide_names(a.construction_facts.iter(), b.construction_facts.iter(), VarKind::Local, &silent);
        fields.declaration_sourced = DeclarationMarks {
            sourced: hide_vars(a.declaration_sourced.sourced.iter(), b.declaration_sourced.sourced.iter(), &silent),
            gradual_narrowings: hide_set(a.declaration_sourced.gradual_narrowings.iter(), b.declaration_sourced.gradual_narrowings.iter(), VarKind::Local, &silent),
            inferred_params: hide_set(a.declaration_sourced.inferred_params.iter(), b.declaration_sourced.inferred_params.iter(), VarKind::Local, &silent),
            global_copies: hide_names(a.declaration_sourced.global_copies.iter(), b.declaration_sourced.global_copies.iter(), VarKind::Local, &silent),
        };
        fields.published_constant_sourced = hide_vars(a.published_constant_sourced.iter(), b.published_constant_sourced.iter(), &silent);
        fields.optimistic_locals = hide_names(a.optimistic_locals.iter(), b.optimistic_locals.iter(), VarKind::Local, &silent);
        fields.optimistic_ivars = hide_names(a.optimistic_ivars.iter(), b.optimistic_ivars.iter(), VarKind::Ivar, &silent);
        fields.local_origins = hide_names(a.local_origins.iter(), b.local_origins.iter(), VarKind::Local, &silent);
        fields.ivar_origins = hide_names(a.ivar_origins.iter(), b.ivar_origins.iter(), VarKind::Ivar, &silent);
        fields.chain_class_origins = hide_chains(a.chain_class_origins.iter(), b.chain_class_origins.iter(), &silent);
        fields.chain_class_guards = hide_chains(a.chain_class_guards.iter(), b.chain_class_guards.iter(), &silent);
        fields.class_narrowing_origins = hide_names(a.class_narrowing_origins.iter(), b.class_narrowing_origins.iter(), VarKind::Local, &silent);
        fields.widened_class_guards = hide_set(a.widened_class_guards.iter(), b.widened_class_guards.iter(), VarKind::Local, &silent);
        // Every hidden mark table takes a fresh stamp: its value may have
        // changed even where the source's stamp matched `acc`'s.
        fields.declaration_sourced_stamp = WriteStamp::next();
        fields.published_constant_sourced_stamp = WriteStamp::next();
        fields.repeated_or_writes_stamp = WriteStamp::next();
        fields.optimistic_locals_stamp = WriteStamp::next();
        fields.optimistic_ivars_stamp = WriteStamp::next();
        fields.local_origins_stamp = WriteStamp::next();
        fields.ivar_origins_stamp = WriteStamp::next();
        fields.guard_records_stamp = WriteStamp::next();
        fields.construction_facts_stamp = WriteStamp::next();
        Self {
            interner_uid: self.interner_uid,
            fields: std::rc::Rc::new(fields),
        }
    }

    /// Value equality over the fields `at_raise_edge` can change, used by
    /// `raised_entries` to skip the plain recording when it matches the
    /// floored entry (upstream `plain == entry`).
    pub(crate) fn raise_edge_same(&self, other: &Self) -> bool {
        let a = &self.fields;
        let b = &other.fields;
        a.locals == b.locals
            && a.ivars == b.ivars
            && a.cvars == b.cvars
            && a.globals == b.globals
            && a.indexed_narrowings == b.indexed_narrowings
            && a.method_chain_narrowings == b.method_chain_narrowings
            && a.constant_narrowings == b.constant_narrowings
            && a.fact_store == b.fact_store
            && a.bot_guard_classes == b.bot_guard_classes
            && a.struct_fold_safe_locals == b.struct_fold_safe_locals
            && a.collection_classes == b.collection_classes
            && a.class_narrowings == b.class_narrowings
            && a.class_assertions == b.class_assertions
            && a.chain_class_narrowings == b.chain_class_narrowings
            && a.declaration_sourced == b.declaration_sourced
            && a.published_constant_sourced == b.published_constant_sourced
            && a.repeated_or_writes == b.repeated_or_writes
            && a.optimistic_locals == b.optimistic_locals
            && a.optimistic_ivars == b.optimistic_ivars
            && a.local_origins == b.local_origins
            && a.ivar_origins == b.ivar_origins
            && a.guard_records == b.guard_records
            && a.construction_facts == b.construction_facts
            && a.chain_class_origins == b.chain_class_origins
            && a.chain_class_guards == b.chain_class_guards
            && a.class_narrowing_origins == b.class_narrowing_origins
            && a.widened_class_guards == b.widened_class_guards
            && a.declined == b.declined
            && a.declined_locals == b.declined_locals
    }
}

fn hide_vars<'a>(
    mine: impl Iterator<Item = &'a Var>,
    theirs: impl Iterator<Item = &'a Var>,
    silent: &impl Fn(VarKind, &str) -> bool,
) -> ImblSet<Var> {
    let mut out: ImblSet<Var> = mine
        .filter(|var| !silent(var_kind(var), var_name(var)))
        .cloned()
        .collect();
    for var in theirs.filter(|var| silent(var_kind(var), var_name(var))) {
        out.insert(var.clone());
    }
    out
}

fn hide_set<'a>(
    mine: impl Iterator<Item = &'a Name>,
    theirs: impl Iterator<Item = &'a Name>,
    kind: VarKind,
    silent: &impl Fn(VarKind, &str) -> bool,
) -> ImblSet<Name> {
    let mut out: ImblSet<Name> = mine.filter(|name| !silent(kind, name)).cloned().collect();
    for name in theirs.filter(|name| silent(kind, name)) {
        out.insert(name.clone());
    }
    out
}

fn hide_names<'a, V: Clone + 'a>(
    mine: impl Iterator<Item = (&'a Name, &'a V)>,
    theirs: impl Iterator<Item = (&'a Name, &'a V)>,
    kind: VarKind,
    silent: &impl Fn(VarKind, &str) -> bool,
) -> ImblMap<Name, V> {
    let mut out: ImblMap<Name, V> = mine
        .filter(|(name, _)| !silent(kind, name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    for (name, value) in theirs {
        if silent(kind, name) {
            out.insert(name.clone(), value.clone());
        }
    }
    out
}

fn hide_chains<'a, V: Clone + 'a>(
    mine: impl Iterator<Item = (&'a ChainKey, &'a V)>,
    theirs: impl Iterator<Item = (&'a ChainKey, &'a V)>,
    silent: &impl Fn(VarKind, &str) -> bool,
) -> ImblMap<ChainKey, V> {
    let key_kind = |key: &ChainKey| match key.receiver {
        Var::Local(_) => VarKind::Local,
        Var::Ivar(_) => VarKind::Ivar,
        Var::Cvar(_) => VarKind::Cvar,
        Var::Global(_) => VarKind::Global,
    };
    let key_name = |key: &ChainKey| var_name(&key.receiver).clone();
    let mut out: ImblMap<ChainKey, V> = mine
        .filter(|(key, _)| !silent(key_kind(key), &key_name(key)))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    for (key, value) in theirs {
        if silent(key_kind(key), &key_name(key)) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// `[plain, entry]` of a rescue chain entered from `entry_scope` by raising
/// from any of `sources` (`raised_entries`, statement_evaluator.rb:3580).
pub(crate) fn raised_entries(
    entry_scope: &Scope,
    sources: Option<&Collector>,
    retried: bool,
    typer: Option<&crate::Typer<'_>>,
    interner: &mut Interner,
) -> (Option<Scope>, Scope) {
    let Some(sources) = sources else {
        return (None, entry_scope.clone());
    };
    let entry = entry_scope.at_raise_edge(sources, retried, typer, interner);
    let plain = entry_scope.at_raise_edge_facts(sources, typer, interner);
    let plain = if plain.raise_edge_same(&entry) {
        None
    } else {
        Some(plain)
    };
    (plain, entry)
}
