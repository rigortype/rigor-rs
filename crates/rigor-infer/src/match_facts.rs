//! Local match-call group facts carried in the flat [`TypeEnv`] under
//! reserved keys (no local or global name starts with `\u{1f}`).
//!
//! The reference records them on the local binding's construction facts
//! (`RegexMatch.match_call_facts`): `match_groups_known`, a group count, and
//! one fact per group index/name whose status the walk knows. A merge keeps
//! only the facts both arms hold, so a status or count survives only when
//! each arm's pattern gives the same one.

use rigor_types::TypeId;

use crate::regex_groups::{Analysis, GroupKey, Status};
use crate::TypeEnv;

const PREFIX: &str = "\u{1f}match:";

/// Whether `name` is a reserved local-match-fact key.
pub(crate) fn is_fact_key(name: &str) -> bool {
    name.starts_with(PREFIX)
}

pub(crate) fn fact_key(local: &str, fact: &str) -> String {
    format!("{PREFIX}{local}:{fact}")
}

fn key(local: &str, fact: &str) -> String {
    fact_key(local, fact)
}

pub(crate) fn is_fact_key_for(name: &str, local: &str) -> bool {
    name.starts_with(format!("{PREFIX}{local}:").as_str())
}

fn key_suffix(key: &GroupKey) -> String {
    match key {
        GroupKey::Index(index) => index.to_string(),
        GroupKey::Name(name) => format!("<{name}>"),
    }
}

fn status_fact(key: &GroupKey, status: Status) -> String {
    let kind = match status {
        Status::Required => "group",
        Status::Never => "never",
        Status::Optional => "optional",
    };
    format!("match_{kind}:{}", key_suffix(key))
}

/// Drop every match fact for `local` — a rebind of the local invalidates the
/// old binding's facts.
pub(crate) fn drop_local(env: &mut TypeEnv, local: &str) {
    let prefix = format!("{PREFIX}{local}:");
    env.retain(|name, _| !name.starts_with(prefix.as_str()));
}

/// The reference construction-fact strings for `analysis` (empty when the
/// pattern's group count is unknown).
pub(crate) fn fact_strings(analysis: &Analysis) -> Vec<String> {
    let Some(count) = analysis.count else {
        return Vec::new();
    };
    let mut facts = vec!["match_groups_known".to_string(), format!("match_count:{count}")];
    facts.extend(
        analysis
            .statuses
            .iter()
            .map(|(key, status)| status_fact(key, *status)),
    );
    facts
}

/// Replace `local`'s match facts with those of `analysis`.
pub(crate) fn set_facts(
    env: &mut TypeEnv,
    local: &str,
    analysis: &Analysis,
    untyped: TypeId,
) {
    drop_local(env, local);
    for fact in fact_strings(analysis) {
        env.insert(std::rc::Rc::from(key(local, &fact)), untyped);
    }
}

pub(crate) fn has_groups_known(env: &TypeEnv, local: &str) -> bool {
    env.contains_key(key(local, "match_groups_known").as_str())
}

pub(crate) fn local_group_count(env: &TypeEnv, local: &str) -> Option<usize> {
    let prefix = key(local, "match_count:");
    env.keys().find_map(|name| {
        name.strip_prefix(prefix.as_str())
            .and_then(|suffix| suffix.parse::<usize>().ok())
    })
}

pub(crate) fn local_group_status(env: &TypeEnv, local: &str, key: &GroupKey) -> Option<Status> {
    for status in [Status::Required, Status::Never, Status::Optional] {
        let fact = status_fact(key, status);
        if env.contains_key(self::key(local, &fact).as_str()) {
            return Some(status);
        }
    }
    None
}
