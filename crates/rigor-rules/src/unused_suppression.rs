//! `suppression.unused` — a `# rigor:disable` / `# rigor:disable-file` marker,
//! or one rule token in it, that suppressed nothing in the run that read it.
//!
//! Ported from the reference's
//! `lib/rigor/analysis/check_rules/unused_suppression.rb` (#2545). The marker
//! grammar is [`crate::suppression`]'s.
//!
//! Reported only where this pass sees every row the token could match:
//!
//! - the token resolves to catalogue ids, none of them in
//!   [`UNUSED_UNKNOWABLE_RULES`] or in `inactive_rules`; `all`, a `plugin.`
//!   token, a `pre-eval` or other non-catalogue token, and a family with one
//!   such member stay silent, and an unknown token is `suppression.unknown-rule`'s;
//! - a line marker matches a row on its own line, a file marker a row anywhere
//!   in the file, and a row counts for every marker and token that covers it;
//! - a marker whose every token is unused is reported once at the comment;
//!   otherwise each unused token is reported at its own column.
//!
//! A row is suppressed only by a marker that names `suppression.unused` itself:
//! `all` and the `suppression` family do not reach it.

use std::collections::HashSet;

use crate::dead_version_guard::{dead_arm_spans, process_runtime};
use crate::{
    all_canonical_rules, match_directive, resolve_rule_token, Diagnostic, Severity, RULE_SPLIT,
    SUPPRESSION_UNUSED,
};
use rigor_parse::LoweredAst;

/// Catalogue ids a per-file pass cannot vouch for, so a token naming one is
/// never reported unused.
const UNUSED_UNKNOWABLE_RULES: &[&str] = &[
    "effect.envelope-exceeded",
    "effect.liskov-widened",
    "effect.unknown-label",
    "effect.annotations-unchecked",
    "rbs.contradicting-signature",
    "call.self-undefined-method",
    "suppression.unused",
];

/// The `suppression.unused` rows for one file, outside a dead version-guard
/// arm: an idle marker there is the same false positive as any other row
/// there. Matched by line, not by the filter's position.
pub fn unused_suppression_diagnostics_for_file(
    ast: &LoweredAst,
    comments: &[(usize, usize, String)],
    produced: &[(usize, &'static str)],
    inactive_rules: Option<&HashSet<String>>,
) -> Vec<Diagnostic> {
    let rows = unused_suppression_diagnostics(comments, produced, inactive_rules);
    if rows.is_empty() {
        return rows;
    }
    let arms = dead_arm_spans(ast, &process_runtime());
    if arms.is_empty() {
        return rows;
    }
    let lines = ast.line_index();
    let arm_lines: Vec<(usize, usize)> = arms
        .into_iter()
        .map(|(start, end)| (lines.line_col(start).0, lines.line_col(end.saturating_sub(1)).0))
        .collect();
    rows.into_iter()
        .filter(|row| {
            let line = lines.line_col(row.start_offset).0;
            !arm_lines.iter().any(|(start, end)| (*start..=*end).contains(&line))
        })
        .collect()
}

/// `suppression.unused`: a marker, or one rule token in it, that matched none
/// of `produced` (every row per-file analysis made for the file before
/// suppression).
pub fn unused_suppression_diagnostics(
    comments: &[(usize, usize, String)],
    produced: &[(usize, &'static str)],
    inactive_rules: Option<&HashSet<String>>,
) -> Vec<Diagnostic> {
    let Some(inactive_rules) = inactive_rules else {
        return Vec::new();
    };
    if inactive_rules.contains(SUPPRESSION_UNUSED) {
        return Vec::new();
    }

    let markers: Vec<Marker<'_>> = comments
        .iter()
        .filter_map(|(line, offset, text)| {
            if let Some(rules) = match_directive(text, "rigor:disable-file") {
                let base = rules.as_ptr() as usize - text.as_ptr() as usize;
                return Some(Marker { line: *line, offset: *offset, kind: Kind::File, rules, base });
            }
            if let Some(rules) = match_directive(text, "rigor:disable") {
                let base = rules.as_ptr() as usize - text.as_ptr() as usize;
                return Some(Marker { line: *line, offset: *offset, kind: Kind::Line, rules, base });
            }
            None
        })
        .collect();
    if markers.is_empty() {
        return Vec::new();
    }

    let mut rows: Vec<(usize, Diagnostic)> = Vec::new();
    for marker in &markers {
        rows.extend(unused_marker_diagnostics(marker, produced, inactive_rules));
    }
    drop_acknowledged_unused(rows, &markers)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Line,
    File,
}

struct Marker<'a> {
    line: usize,
    /// Absolute byte offset of the comment's `#`.
    offset: usize,
    kind: Kind,
    /// The captured rule-token tail of the comment text.
    rules: &'a str,
    /// Byte offset of `rules` within the comment text.
    base: usize,
}

fn token_spans(rules: &str) -> Vec<(&str, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (index, ch) in rules.char_indices() {
        let delimiter = RULE_SPLIT.contains(&ch);
        if delimiter {
            if let Some(begin) = start.take() {
                spans.push((&rules[begin..index], begin));
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        spans.push((&rules[begin..], begin));
    }
    spans
}

fn marker_tokens(rules: &str) -> Vec<&str> {
    token_spans(rules).into_iter().map(|(token, _)| token).collect()
}

fn unused_marker_diagnostics(
    marker: &Marker<'_>,
    produced: &[(usize, &'static str)],
    inactive_rules: &HashSet<String>,
) -> Vec<(usize, Diagnostic)> {
    let tokens = token_spans(marker.rules);
    let total = tokens.len();
    let unused: Vec<(&str, usize)> = tokens
        .into_iter()
        .filter(|(token, _)| {
            let Some(rules) = reportable_rules(token, inactive_rules) else { return false };
            !produced.iter().any(|(line, rule)| {
                rules.contains(rule) && (marker.kind == Kind::File || *line == marker.line)
            })
        })
        .collect();
    if unused.is_empty() {
        return Vec::new();
    }

    let marker_name = match marker.kind {
        Kind::File => "rigor:disable-file",
        Kind::Line => "rigor:disable",
    };
    if unused.len() == total {
        let names: Vec<&str> = unused.iter().map(|(token, _)| *token).collect();
        vec![(
            marker.line,
            unused_diagnostic(marker, 0, marker_name, &names, true),
        )]
    } else {
        unused
            .into_iter()
            .map(|(token, offset)| {
                (
                    marker.line,
                    unused_diagnostic(marker, marker.base + offset, marker_name, &[token], false),
                )
            })
            .collect()
    }
}

/// The catalogue ids `token` stands for when a per-file pass can say it
/// matched nothing, else `None`.
fn reportable_rules(token: &str, inactive_rules: &HashSet<String>) -> Option<Vec<&'static str>> {
    // `plugin.api-surface` is a catalogue id, but the token is also the
    // whole-plugin token of a plugin named `api-surface`, whose rows a separate
    // filter matches.
    if token.starts_with("plugin.") {
        return None;
    }
    let rules = resolve_rule_token(token)?;
    if rules.is_empty() {
        return None;
    }
    let catalogue = all_canonical_rules();
    if !rules.iter().all(|rule| {
        catalogue.contains(rule)
            && !UNUSED_UNKNOWABLE_RULES.contains(rule)
            && !inactive_rules.contains(*rule)
    }) {
        return None;
    }
    Some(rules)
}

fn unused_diagnostic(
    marker: &Marker<'_>,
    offset_within_comment: usize,
    marker_name: &str,
    tokens: &[&str],
    whole: bool,
) -> Diagnostic {
    let named = tokens
        .iter()
        .map(|token| format!("`{token}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    let scope = if marker.kind == Kind::File { "in this file" } else { "on this line" };
    let subject = if whole {
        format!("`# {marker_name} {}`", tokens.join(", "))
    } else {
        format!("{named} in `# {marker_name}`")
    };
    let remedy = if whole { "remove the comment" } else { "remove the token" };
    Diagnostic {
        rule_id: SUPPRESSION_UNUSED,
        start_offset: marker.offset + offset_within_comment,
        end_offset: marker.offset + offset_within_comment,
        message: format!(
            "{subject} suppressed nothing: no {named} diagnostic was reported {scope} in this run, \
             so {remedy}."
        ),
        severity: Severity::Info,
        source_family: "builtin",
        receiver_type: None,
        receiver_classes: None,
        method_name: None,
        project_definition_site: None,
    }
}

/// A `suppression.unused` row answers only to a marker naming that id exactly,
/// on its line or file-wide.
fn drop_acknowledged_unused(
    rows: Vec<(usize, Diagnostic)>,
    markers: &[Marker<'_>],
) -> Vec<Diagnostic> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut file_wide = false;
    let mut lines: HashSet<usize> = HashSet::new();
    for marker in markers {
        if !marker_tokens(marker.rules).contains(&SUPPRESSION_UNUSED) {
            continue;
        }
        match marker.kind {
            Kind::File => file_wide = true,
            Kind::Line => {
                lines.insert(marker.line);
            }
        }
    }
    if file_wide {
        return Vec::new();
    }
    rows.into_iter()
        .filter(|(line, _)| !lines.contains(line))
        .map(|(_, diagnostic)| diagnostic)
        .collect()
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn diag(rule: &'static str, line: usize) -> (usize, &'static str) {
        (line, rule)
    }

    fn comments(items: &[(usize, &str)]) -> Vec<(usize, usize, String)> {
        items
            .iter()
            .map(|(line, text)| (*line, 0, (*text).to_string()))
            .collect()
    }

    #[test]
    fn line_file_and_partial_unused_messages() {
        let inactive = HashSet::new();
        let rows = unused_suppression_diagnostics(
            &comments(&[
                (2, "# rigor:disable call.undefined-method"),
                (1, "# rigor:disable-file flow.dead-assignment"),
                (2, "# rigor:disable call.undefined-method, call.wrong-arity"),
            ]),
            &[diag("call.undefined-method", 2)],
            Some(&inactive),
        );
        assert_eq!(rows.len(), 2, "line token is used; file + partial unused");
        assert_eq!(
            rows[0].message,
            "`# rigor:disable-file flow.dead-assignment` suppressed nothing: no \
             `flow.dead-assignment` diagnostic was reported in this file in this run, so \
             remove the comment."
        );
        assert_eq!(
            rows[1].message,
            "`call.wrong-arity` in `# rigor:disable` suppressed nothing: no \
             `call.wrong-arity` diagnostic was reported on this line in this run, so \
             remove the token."
        );
    }

    #[test]
    fn blanket_and_unknown_tokens_stay_silent_and_unused_ack_drops_rows() {
        let inactive = HashSet::new();
        let produced = [diag("call.undefined-method", 9)];
        assert!(unused_suppression_diagnostics(
            &comments(&[(2, "# rigor:disable all"), (3, "# rigor:disable nope.rule")]),
            &produced,
            Some(&inactive),
        )
        .is_empty());
        // An unused token in the `suppression` family is not suppressed by `all`
        // or the family, only by naming `suppression.unused` itself.
        let rows = unused_suppression_diagnostics(
            &comments(&[(2, "# rigor:disable call.wrong-arity")]),
            &produced,
            Some(&inactive),
        );
        assert_eq!(rows.len(), 1);
        let ack = unused_suppression_diagnostics(
            &comments(&[
                (2, "# rigor:disable call.wrong-arity"),
                (1, "# rigor:disable-file suppression.unused"),
            ]),
            &produced,
            Some(&inactive),
        );
        assert!(ack.is_empty());
    }

    #[test]
    fn inactive_rule_token_is_not_reported() {
        let mut inactive = HashSet::new();
        inactive.insert("call.wrong-arity".to_string());
        let rows = unused_suppression_diagnostics(
            &comments(&[(2, "# rigor:disable call.wrong-arity")]),
            &[],
            Some(&inactive),
        );
        assert!(rows.is_empty());
    }
}
