//! Upstream v0.5.1 (rigortype/rigor#3732, #3769, #3771, #3895) — the
//! `:class_mixed` mark and its three discharges: per-name `records?` /
//! `every_name?` (with the `ActiveSupport::Concern` narrowing), the
//! same-definer discharge (`InertModules` + `ValueUses` + `module_hooked?`),
//! and the class-side `open?` read. A decline-only port.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rigor_index::CoreIndex;
use rigor_parse::EnvelopeMark;

use super::{DefKind, SourceIndex};

const MIXIN_HOOK_NAMES: [&str; 7] = [
    "included",
    "extended",
    "prepended",
    "inherited",
    "append_features",
    "prepend_features",
    "extend_object",
];
const CONCERN_DSL_CALLS: [&str; 3] = ["class_methods", "included", "prepended"];
const CONCERN_PATCH_NAMES: [&str; 5] = [
    "class_methods",
    "included",
    "prepended",
    "append_features",
    "prepend_features",
];
const CLASS_OBJECT_ANCESTORS: [&str; 5] = ["Class", "Module", "Object", "Kernel", "BasicObject"];

#[derive(Default)]
pub(crate) struct ClassMixedView {
    /// The project-wide listed modules (`None` when nothing is listed).
    pub(crate) mark: Option<Vec<String>>,
    /// `root => modules` mixed into a `root` object's singleton class.
    pub(crate) on: HashMap<String, Vec<String>>,
}

fn last_segment(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

fn has(env: &HashMap<String, HashSet<EnvelopeMark>>, owner: &str, mark: &EnvelopeMark) -> bool {
    env.get(owner).is_some_and(|s| s.contains(mark))
}

fn aliased_via(env: &HashMap<String, HashSet<EnvelopeMark>>, entries: &HashSet<EnvelopeMark>) -> bool {
    entries.iter().any(|m| match m {
        EnvelopeMark::ClassMixedVia(via) => has(env, via, &EnvelopeMark::ConstantAlias),
        _ => false,
    })
}

fn aliased_on(env: &HashMap<String, HashSet<EnvelopeMark>>, entries: &HashSet<EnvelopeMark>) -> bool {
    entries.iter().any(|m| match m {
        EnvelopeMark::ClassMixedOn(class) => has(env, class, &EnvelopeMark::ConstantAlias),
        _ => false,
    })
}

impl SourceIndex {
    pub(crate) fn class_mixed_view(&self, core: Option<&CoreIndex>) -> Arc<ClassMixedView> {
        let key = core.map_or(0usize, |c| c as *const CoreIndex as usize);
        let cache = self
            .class_mixed_view
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()));
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(&key) {
                return hit.clone();
            }
        }
        let view = Arc::new(self.compute_class_mixed_view(core));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(key).or_insert_with(|| view.clone()).clone()
    }

    fn compute_class_mixed_view(&self, core: Option<&CoreIndex>) -> ClassMixedView {
        let env = &self.ancestry.envelopes;
        let listable = |owner: &str| -> bool {
            has(env, owner, &EnvelopeMark::Module)
                || core.is_some_and(|c| c.is_qualified_module(owner))
        };
        let mut on: HashMap<String, Vec<String>> = HashMap::new();
        let mut seeds: Vec<String> = Vec::new();
        for (owner, entries) in env {
            let is_seed = entries.contains(&EnvelopeMark::ClassMixed)
                || aliased_via(env, entries)
                || aliased_on(env, entries);
            for m in entries {
                if let EnvelopeMark::ClassMixedOn(class) = m {
                    if listable(owner) {
                        let list = on.entry(class.clone()).or_default();
                        if !list.contains(owner) {
                            list.push(owner.clone());
                        }
                    }
                }
            }
            if is_seed {
                seeds.push(owner.clone());
            }
        }
        let mut listed: Vec<String> = seeds
            .iter()
            .filter(|o| listable(o))
            .cloned()
            .collect();
        let hooks = self.class_mixed_hooks_listed(env, &seeds, &listable);
        for h in hooks {
            if !listed.contains(&h) {
                listed.push(h);
            }
        }
        listed.sort();
        listed.dedup();
        ClassMixedView {
            mark: if listed.is_empty() { None } else { Some(listed) },
            on,
        }
    }

    /// `ClassMixedHooks.listed`.
    fn class_mixed_hooks_listed(
        &self,
        env: &HashMap<String, HashSet<EnvelopeMark>>,
        seeds: &[String],
        listable: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let hosts: HashMap<String, &HashSet<EnvelopeMark>> = env
            .iter()
            .filter(|(_, entries)| entries.contains(&EnvelopeMark::HookTargets))
            .map(|(owner, entries)| (owner.clone(), entries))
            .collect();
        if hosts.is_empty() {
            return Vec::new();
        }
        let empty = HashSet::new();
        let bucket = env.get("<hook-reach>").unwrap_or(&empty);
        let mut by_last: HashMap<String, Vec<String>> = HashMap::new();
        for owner in hosts.keys() {
            by_last
                .entry(last_segment(owner).to_string())
                .or_default()
                .push(owner.clone());
        }
        let mut reached: HashSet<String> = HashSet::new();
        if bucket.contains(&EnvelopeMark::ClassReachedAny) {
            for name in by_last.keys() {
                reached.insert(name.clone());
            }
            return self.class_mixed_hooks_spread(reached, &HashMap::new(), &hosts, &by_last, listable);
        }
        let mut inert: HashMap<String, Vec<String>> = HashMap::new();
        let mut fixed: HashMap<String, Vec<String>> = HashMap::new();
        for m in bucket {
            if let EnvelopeMark::Inert {
                module,
                receiver,
                class_receiver,
            } = m
            {
                let edges = if *class_receiver { &mut fixed } else { &mut inert };
                edges
                    .entry(receiver.clone())
                    .or_default()
                    .push(module.clone());
            }
        }
        for seed in seeds {
            reached.insert(last_segment(seed).to_string());
        }
        let names: Vec<String> = by_last
            .keys()
            .chain(inert.keys())
            .cloned()
            .collect();
        for name in names {
            if bucket.contains(&EnvelopeMark::Escaped(name.clone())) {
                reached.insert(name);
            }
        }
        let written_any = bucket.contains(&EnvelopeMark::WrittenAny);
        for edges in [&inert, &fixed] {
            for (receiver, names) in edges {
                if written_any || bucket.contains(&EnvelopeMark::Written(receiver.clone())) {
                    for name in names {
                        reached.insert(name.clone());
                    }
                }
            }
        }
        for (owner, entries) in env {
            if self.class_mixed_directly_reached(env, entries) {
                reached.insert(last_segment(owner).to_string());
            }
        }
        self.class_mixed_hooks_spread(reached, &inert, &hosts, &by_last, listable)
    }

    fn class_mixed_directly_reached(
        &self,
        env: &HashMap<String, HashSet<EnvelopeMark>>,
        entries: &HashSet<EnvelopeMark>,
    ) -> bool {
        if entries.contains(&EnvelopeMark::ClassReached) {
            return true;
        }
        entries.iter().any(|m| match m {
            EnvelopeMark::ClassReachedVia(via) => has(env, via, &EnvelopeMark::ConstantAlias),
            _ => false,
        })
    }

    fn class_mixed_hooks_spread(
        &self,
        mut reached: HashSet<String>,
        inert: &HashMap<String, Vec<String>>,
        hosts: &HashMap<String, &HashSet<EnvelopeMark>>,
        by_last: &HashMap<String, Vec<String>>,
        listable: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut queue: Vec<String> = reached.iter().cloned().collect();
        let mut extra: Vec<String> = Vec::new();
        let reach = |name: String, reached: &mut HashSet<String>, queue: &mut Vec<String>| {
            if reached.insert(name.clone()) {
                queue.push(name);
            }
        };
        let mut i = 0;
        while i < queue.len() {
            let name = queue[i].clone();
            i += 1;
            if let Some(mods) = inert.get(&name) {
                for m in mods {
                    reach(m.clone(), &mut reached, &mut queue);
                }
            }
            if let Some(host_list) = by_last.get(&name) {
                for host in host_list {
                    if let Some(entries) = hosts.get(host) {
                        for m in entries.iter() {
                            let (target, mixes) = match m {
                                EnvelopeMark::HookMixes(t) => (Some(t), true),
                                EnvelopeMark::HookExtends(t) => (Some(t), false),
                                _ => (None, false),
                            };
                            let Some(target) = target else { continue };
                            if mixes && listable(target) && !extra.contains(target) {
                                extra.push(target.clone());
                            }
                            reach(last_segment(target).to_string(), &mut reached, &mut queue);
                        }
                    }
                }
            }
        }
        extra
    }

    pub(crate) fn class_mixed_instance_mark(
        &self,
        core: Option<&CoreIndex>,
        root: &str,
    ) -> Option<Vec<String>> {
        let view = self.class_mixed_view(core);
        let global = view.mark.clone().unwrap_or_default();
        let extra = view.on.get(root).cloned().unwrap_or_default();
        if extra.is_empty() {
            return view.mark.clone();
        }
        let mut listed = global;
        for e in extra {
            if !listed.contains(&e) {
                listed.push(e);
            }
        }
        listed.sort();
        if listed.is_empty() {
            None
        } else {
            Some(listed)
        }
    }

    pub(crate) fn class_mixed_global_listed(
        &self,
        core: Option<&CoreIndex>,
    ) -> Option<Vec<String>> {
        self.class_mixed_view(core).mark.clone()
    }

    /// `ClassMixed.compute`: true when the mark is discharged for `name`
    /// (no listed module's closure answers it).
    pub(crate) fn class_mixed_discharged(
        &self,
        core: &CoreIndex,
        listed: &[String],
        name: &str,
    ) -> bool {
        let mut seen = HashSet::new();
        let answered = listed
            .iter()
            .any(|owner| self.class_mixed_module_answers(core, owner, name, &mut seen));
        !answered
    }

    fn class_mixed_module_answers(
        &self,
        core: &CoreIndex,
        owner: &str,
        name: &str,
        seen: &mut HashSet<String>,
    ) -> bool {
        if !seen.insert(owner.to_string()) {
            return false;
        }
        if !self.known_user(owner) {
            return self.class_mixed_entry_answers(core, owner, name)
                || self.class_mixed_rbs_answers(core, &[owner.to_string()], owner, name, false);
        }
        let Some(chain) = self.instance_chain_with_core(owner, Some(core)) else {
            return true;
        };
        for entry in &chain.entries {
            match entry {
                super::resolution_chain::ChainEntry::Project(q) => {
                    if self.class_mixed_entry_answers(core, q, name) {
                        return true;
                    }
                }
                super::resolution_chain::ChainEntry::External { raw, from } => {
                    let candidates = self.lexical_candidates(from, raw);
                    let declared: Vec<String> = candidates
                        .iter()
                        .filter(|c| self.class_mixed_declared_module(c))
                        .cloned()
                        .collect();
                    if declared.is_empty() {
                        if self.class_mixed_rbs_answers(core, &candidates, raw, name, true) {
                            return true;
                        }
                    } else if declared
                        .iter()
                        .any(|c| self.class_mixed_module_answers(core, c, name, seen))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn class_mixed_entry_answers(&self, core: &CoreIndex, owner: &str, name: &str) -> bool {
        self.class_mixed_records_name(owner, name) || self.class_mixed_every_name(core, owner)
    }

    fn class_mixed_declared_module(&self, owner: &str) -> bool {
        has(&self.ancestry.envelopes, owner, &EnvelopeMark::Module)
    }

    fn class_mixed_records_name(&self, owner: &str, name: &str) -> bool {
        self.owner_defines(owner, name, DefKind::Instance)
            || self.owner_defines(owner, name, DefKind::Singleton)
            || self.project_declares_method(None, owner, name)
            || self.project_declares_singleton_method(owner, name)
            || self.method_visibility(owner, name).is_some()
            || self
                .ancestry
                .macro_names
                .contains(&(owner.to_string(), name.to_string()))
            || self
                .ancestry
                .possible
                .contains(&(owner.to_string(), name.to_string()))
            || self
                .ancestry
                .possible_singletons
                .contains(&(owner.to_string(), name.to_string()))
    }

    fn class_mixed_rbs_known(&self, core: &CoreIndex, candidate: &str) -> bool {
        let c = candidate.strip_prefix("::").unwrap_or(candidate);
        core.knows_qualified_class(c) || core.knows_class(c)
    }

    fn class_mixed_rbs_has(&self, core: &CoreIndex, candidate: &str, name: &str) -> bool {
        let c = candidate.strip_prefix("::").unwrap_or(candidate);
        if core.knows_qualified_class(c) {
            core.qualified_class_has_method(c, name)
        } else {
            core.class_has_method(c, name)
        }
    }

    fn class_mixed_rbs_answers(
        &self,
        core: &CoreIndex,
        candidates: &[String],
        _raw: &str,
        name: &str,
        unknown: bool,
    ) -> bool {
        let known: Vec<&String> = candidates
            .iter()
            .filter(|c| self.class_mixed_rbs_known(core, c))
            .collect();
        if known.is_empty() {
            return unknown;
        }
        known
            .iter()
            .any(|c| self.class_mixed_rbs_has(core, c, name))
    }

    // --- every_name? and the concern narrowing (#3895) ---------------------

    pub(crate) fn class_mixed_every_name(&self, core: &CoreIndex, owner: &str) -> bool {
        let cache = self
            .class_mixed_every
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()));
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = guard.get(owner) {
                return *hit;
            }
        }
        let value = self.read_class_mixed_every(core, owner);
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(owner.to_string(), value);
        value
    }

    fn read_class_mixed_every(&self, core: &CoreIndex, owner: &str) -> bool {
        let env = &self.ancestry.envelopes;
        let bucket = env.get(owner);
        let concern = self.class_mixed_concern(core, bucket);
        if let Some(entries) = bucket {
            for m in entries {
                let every = match m {
                    EnvelopeMark::ComputedDefiner { .. } => true,
                    EnvelopeMark::HookBodyCall { name, .. } => {
                        !concern || !self.class_mixed_inert_call(core, name)
                    }
                    EnvelopeMark::BodyCall(name) => {
                        if !concern {
                            true
                        } else {
                            !CONCERN_DSL_CALLS.contains(&name.as_str())
                                && !self.class_mixed_inert_call(core, name)
                        }
                    }
                    _ => false,
                };
                if every {
                    return true;
                }
            }
            if entries.contains(&EnvelopeMark::Dynamic)
                || entries.contains(&EnvelopeMark::OpenNames)
                || entries.contains(&EnvelopeMark::OpenInstanceNames)
                || entries.contains(&EnvelopeMark::OpenSingletonNames)
            {
                return true;
            }
            for hook in MIXIN_HOOK_NAMES {
                if entries.contains(&EnvelopeMark::SingletonHook(hook.to_string())) {
                    return true;
                }
            }
        }
        MIXIN_HOOK_NAMES.iter().any(|hook| {
            self.project_declares_singleton_method(owner, hook)
                || self.owner_defines(owner, hook, DefKind::Singleton)
                || self
                    .singleton_methods
                    .get(owner)
                    .is_some_and(|m| m.contains(*hook))
                || self
                    .ancestry
                    .object_singleton_definers
                    .contains(&(owner.to_string(), hook.to_string()))
        })
    }

    fn class_mixed_concern(
        &self,
        _core: &CoreIndex,
        bucket: Option<&HashSet<EnvelopeMark>>,
    ) -> bool {
        let Some(entries) = bucket else { return false };
        if !entries.contains(&EnvelopeMark::ConcernClassMethods) {
            return false;
        }
        !self.class_mixed_concern_patched()
    }

    fn class_mixed_concern_patched(&self) -> bool {
        const CONCERN: &str = "ActiveSupport::Concern";
        for name in CONCERN_PATCH_NAMES {
            if self.project_declares_method(None, CONCERN, name)
                || self.owner_defines(CONCERN, name, DefKind::Instance)
            {
                return true;
            }
        }
        // A direct project ancestor that defines one of the DSL methods may
        // replace its behaviour; without the patch's AST in the index, any
        // project definition of one is treated as a patch (decline-only).
        self.override_ancestor_names(CONCERN).iter().any(|owner| {
            CONCERN_PATCH_NAMES.iter().any(|name| {
                self.project_declares_method(None, owner, name)
                    || self.owner_defines(owner, name, DefKind::Instance)
                    || self.discovered_methods.get(owner).is_some_and(|m| m.contains(*name))
            })
        })
    }

    fn class_mixed_inert_call(&self, _core: &CoreIndex, name: &str) -> bool {
        if !inert_call_pattern(name) {
            return false;
        }
        if self.class_mixed_missing_answers() {
            return false;
        }
        if !self.project_defines_method_name(name) {
            return true;
        }
        !self.class_mixed_macro_names().contains(name)
    }

    fn class_mixed_missing_answers(&self) -> bool {
        for owner in CLASS_OBJECT_ANCESTORS {
            if self.project_declares_method(None, owner, "method_missing")
                || self.owner_defines(owner, "method_missing", DefKind::Instance)
                || self
                    .discovered_methods
                    .get(owner)
                    .is_some_and(|m| m.contains("method_missing"))
            {
                return true;
            }
        }
        for (owner, methods) in &self.singleton_methods {
            if methods.contains("method_missing")
                && self.project_declares_module(owner) != Some(true)
            {
                return true;
            }
        }
        for (owner, method) in &self.ancestry.object_singleton_definers {
            if method == "method_missing" && self.project_declares_module(owner) != Some(true) {
                return true;
            }
        }
        false
    }

    fn class_mixed_macro_names(&self) -> HashSet<String> {
        let mut names = HashSet::new();
        for methods in self.singleton_methods.values() {
            names.extend(methods.iter().cloned());
        }
        for ((method, kind), owners) in &self.definers {
            if *kind == DefKind::Singleton && !owners.is_empty() {
                names.insert(method.clone());
            }
        }
        for (_, method) in &self.ancestry.object_singleton_definers {
            names.insert(method.clone());
        }
        let class_object_owner = |owner: &str| {
            CLASS_OBJECT_ANCESTORS.contains(&owner) || self.project_declares_module(owner) == Some(true)
        };
        for (owner, methods) in &self.discovered_methods {
            if class_object_owner(owner) {
                names.extend(methods.iter().cloned());
            }
        }
        for (owner, entry) in &self.override_classes {
            if class_object_owner(owner) {
                names.extend(entry.methods.iter().cloned());
                names.extend(entry.method_visibilities.keys().cloned());
            }
            for r in &entry.refines {
                names.extend(r.names.iter().cloned());
            }
        }
        for ((method, kind), owners) in &self.definers {
            if *kind == DefKind::Instance && owners.iter().any(|o| class_object_owner(o)) {
                names.insert(method.clone());
            }
        }
        for (owner, method) in &self.ancestry.possible {
            if class_object_owner(owner) {
                names.insert(method.clone());
            }
        }
        names
    }

    // --- same_definer? (#3769) --------------------------------------------

    pub(crate) fn class_mixed_same_definer(
        &self,
        core: &CoreIndex,
        listed: &[String],
        name: &str,
        definer: Option<&str>,
    ) -> bool {
        let Some(definer) = definer else { return false };
        match self.class_mixed_answerers(core, listed, name) {
            None => false,
            Some(found) => found.len() == 1 && found[0] == definer,
        }
    }

    fn class_mixed_answerers(
        &self,
        core: &CoreIndex,
        listed: &[String],
        name: &str,
    ) -> Option<Vec<String>> {
        if self.class_mixed_module_hooked(core) {
            return None;
        }
        let mut seen = HashSet::new();
        let mut found: Vec<String> = Vec::new();
        for owner in listed {
            if self.class_mixed_collect_answerers(core, owner, name, &mut seen, &mut found) {
                return None;
            }
        }
        found.dedup();
        Some(found)
    }

    fn class_mixed_module_hooked(&self, core: &CoreIndex) -> bool {
        if MIXIN_HOOK_NAMES
            .iter()
            .any(|hook| self.class_mixed_records_name("Module", hook))
        {
            return true;
        }
        if self.class_mixed_every_name(core, "Module") {
            return true;
        }
        if self
            .ancestry
            .include_listed
            .get("Module")
            .is_some_and(|v| !v.is_empty())
            || self
                .ancestry
                .written
                .get("Module")
                .is_some_and(|v| !v.is_empty())
            || self
                .override_classes
                .get("Module")
                .is_some_and(|e| !e.includes.is_empty())
        {
            return true;
        }
        self.class_mixed_value_bucket()
            .contains(&EnvelopeMark::MixinRedefined)
    }

    fn class_mixed_value_bucket(&self) -> &HashSet<EnvelopeMark> {
        static EMPTY: std::sync::OnceLock<HashSet<EnvelopeMark>> = std::sync::OnceLock::new();
        self.ancestry
            .envelopes
            .get("<value-used>")
            .unwrap_or_else(|| EMPTY.get_or_init(HashSet::new))
    }

    fn class_mixed_value_used(&self, owner: &str) -> bool {
        let uses = self.class_mixed_value_bucket();
        let segments: Vec<&str> = owner.split("::").collect();
        (0..segments.len()).any(|start| {
            let suffix = segments[start..].join("::");
            uses.contains(&EnvelopeMark::ValueUse(suffix))
        })
    }

    fn class_mixed_inert(&self, owner: &str) -> bool {
        has(&self.ancestry.envelopes, owner, &EnvelopeMark::Module)
            && !has(&self.ancestry.envelopes, owner, &EnvelopeMark::NotInert)
            && !self.class_mixed_value_used(owner)
    }

    fn class_mixed_collect_answerers(
        &self,
        core: &CoreIndex,
        owner: &str,
        name: &str,
        seen: &mut HashSet<String>,
        found: &mut Vec<String>,
    ) -> bool {
        if !seen.insert(owner.to_string()) {
            return false;
        }
        if !self.known_user(owner) {
            if self.class_mixed_declared_module(owner) {
                return !self.class_mixed_inert(owner);
            }
            return self.class_mixed_core_answers(core, &[owner.to_string()], name, found);
        }
        let Some(chain) = self.instance_chain_with_core(owner, Some(core)) else {
            return true;
        };
        for entry in &chain.entries {
            match entry {
                super::resolution_chain::ChainEntry::External { raw, from } => {
                    let candidates = self.lexical_candidates(from, raw);
                    let declared: Vec<String> = candidates
                        .iter()
                        .filter(|c| self.class_mixed_declared_module(c))
                        .cloned()
                        .collect();
                    if declared.is_empty() {
                        if self.class_mixed_core_answers(core, &candidates, name, found) {
                            return true;
                        }
                    } else if declared
                        .iter()
                        .any(|c| self.class_mixed_collect_answerers(core, c, name, seen, found))
                    {
                        return true;
                    }
                }
                super::resolution_chain::ChainEntry::Project(q) => {
                    if !self.class_mixed_inert(q) {
                        return true;
                    }
                    if self.class_mixed_every_name(core, q) {
                        return true;
                    }
                    if self.class_mixed_records_name(q, name) && !found.contains(q) {
                        found.push(q.clone());
                    }
                }
            }
        }
        false
    }

    fn class_mixed_core_answers(
        &self,
        core: &CoreIndex,
        candidates: &[String],
        name: &str,
        found: &mut Vec<String>,
    ) -> bool {
        let known: Vec<&String> = candidates
            .iter()
            .filter(|c| self.class_mixed_rbs_known(core, c))
            .collect();
        if known.is_empty() {
            return true;
        }
        if known.iter().any(|c| {
            !core.core_or_stdlib_class(c) || self.class_mixed_value_used(c)
        }) {
            return true;
        }
        for candidate in known {
            if self.class_mixed_rbs_has(core, candidate, name) && !found.contains(candidate) {
                found.push(candidate.clone());
            }
        }
        false
    }

    // --- class-side open? (ProjectSingleton) ------------------------------

    pub fn class_mixed_singleton_open(
        &self,
        core: &CoreIndex,
        _class_name: &str,
        method: &str,
    ) -> bool {
        let Some(listed) = self.class_mixed_global_listed(Some(core)) else {
            return false;
        };
        !self.class_mixed_discharged(core, &listed, method)
    }
}

fn inert_call_pattern(name: &str) -> bool {
    if matches!(name, "raise" | "fail" | "validate" | "validates") {
        return true;
    }
    for prefix in ["before", "after", "around", "validate", "validates"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if rest.is_empty() {
                return true;
            }
            if let Some(suffix) = rest.strip_prefix('_') {
                if !suffix.is_empty()
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                {
                    return true;
                }
            }
        }
    }
    false
}
