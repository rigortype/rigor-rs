//! N9 inline-RBS decline facts (rigor-rs issue #1465).
//!
//! At the `v0.4.9` pin the reference does not read inline RBS annotations
//! (`#: …`, `# @rbs …`), while from `v0.5.0` it does. The port reads none
//! either (ADR-0035), so a member whose inline annotation is wider than its
//! body can make the port report what the future reference cannot. This module
//! detects the files the reference's `BuiltinReader` would read and the
//! members that carry annotations, so the source index can decline their
//! body-derived contract (return / arity / argument / possible-nil).
//!
//! Detection mirrors the v0.5.1 `BuiltinReader` presence gate:
//! * `ANNOTATION_CANDIDATE = /\A#\s*(?::|\[|@(?:rbs|extrbs))/` on any comment;
//! * `# rbs_inline: disabled` anywhere opts the file out;
//! * `#:<word>:` RDoc directives (`#:nodoc:`, `#:stopdoc:`, …) are not
//!   annotations (`RDOC_DIRECTIVE_COMMENT = /\A#:[a-z_][\w-]*:/`);
//! * a member annotation is a leading/trailing `#:` (non-RDoc), a leading
//!   `# @rbs` / `# @extrbs`, or an attr trailing `#: Type`;
//! * a class/module with a leading (or body-level) `@rbs generic`,
//!   `@rbs inherits`, `@rbs!` or `@rbs module-self` is declined as a whole.

use crate::ruby_prism::{CommentType, ParseResult};

use super::{Node, Span};

/// The per-file inline-RBS decline facts computed once at lowering.
#[derive(Clone, Default, Debug)]
pub struct InlineRbsFacts {
    /// Whether the file is a reference inline-RBS candidate (has an annotation
    /// candidate comment and no `# rbs_inline: disabled` opt-out).
    candidate: bool,
    /// Sorted spans of every `def` node that is annotated (or lives inside a
    /// class/module declined as a whole).
    declined_def_spans: Vec<Span>,
    /// `(owner class/module name, member name)` pairs of annotated members
    /// (and every member of a class-level annotated class/module), for the
    /// call-site and rule declines. Owner `"<toplevel>"` for top-level defs.
    declined_members: Vec<(String, String)>,
}

impl InlineRbsFacts {
    /// Whether this file is a candidate for the reference's inline-RBS reader.
    pub fn candidate(&self) -> bool {
        self.candidate
    }

    /// Whether the `def` at `span` is annotated / inside a declined class.
    pub fn declined_def(&self, span: Span) -> bool {
        if self.declined_def_spans.is_empty() {
            return false;
        }
        let i = self.declined_def_spans.partition_point(|s| s.0 < span.0);
        self.declined_def_spans[i..]
            .iter()
            .take_while(|s| s.0 == span.0)
            .any(|s| *s == span || (s.0 <= span.0 && span.1 <= s.1))
    }

    /// The declined `(owner, member)` pairs, sorted and deduplicated.
    pub fn declined_members(&self) -> &[(String, String)] {
        &self.declined_members
    }
}

struct Comment {
    start: usize,
    end: usize,
    start_line: usize,
    end_line: usize,
    column: usize,
    trailing: bool,
    text: String,
}

struct Block {
    start_line: usize,
    end_line: usize,
    column: usize,
    leading: bool,
    lines: Vec<String>,
}

/// Compute the inline-RBS facts for one lowered file.
pub(crate) fn compute(
    result: &ParseResult<'_>,
    source: &[u8],
    nodes: &[Node],
    line_starts: &[usize],
) -> InlineRbsFacts {
    if source.is_empty() {
        return InlineRbsFacts::default();
    }
    let line_of = |offset: usize| -> usize {
        let clamped = offset.min(source.len());
        line_starts.partition_point(|&s| s <= clamped)
    };
    let line_start_of = |offset: usize| -> usize {
        let line = line_of(offset);
        line_starts[line - 1]
    };
    let mut comments: Vec<Comment> = Vec::new();
    for comment in result.comments() {
        if comment.type_() == CommentType::EmbDocComment {
            continue;
        }
        let loc = comment.location();
        let start = loc.start_offset().min(source.len());
        let end = loc.end_offset().min(source.len());
        if end <= start {
            continue;
        }
        let text = String::from_utf8_lossy(&source[start..end]).into_owned();
        let start_line = line_of(start);
        let end_line = line_of(end.saturating_sub(1));
        let line_start = line_start_of(start);
        let trailing = source[line_start..start].iter().any(|b| !b.is_ascii_whitespace());
        let column = start.saturating_sub(line_start);
        comments.push(Comment {
            start,
            end,
            start_line,
            end_line,
            column,
            trailing,
            text,
        });
    }
    if comments.iter().any(|c| is_disabled_magic_comment(&c.text)) {
        return InlineRbsFacts::default();
    }
    let candidate = comments.iter().any(|c| is_annotation_candidate(&c.text));
    if !candidate {
        return InlineRbsFacts::default();
    }

    // Group comments into CommentBlock-shaped runs: consecutive lines at the
    // same start column, where each continuation is own-line (matching
    // RBS::AST::Ruby::CommentBlock.build).
    let mut blocks: Vec<Block> = Vec::new();
    for c in &comments {
        if let Some(last) = blocks.last_mut() {
            if last.end_line + 1 == c.start_line && last.column == c.column && !c.trailing {
                last.end_line = c.end_line;
                last.lines.push(c.text.clone());
                continue;
            }
        }
        blocks.push(Block {
            start_line: c.start_line,
            end_line: c.end_line,
            column: c.column,
            leading: !c.trailing,
            lines: vec![c.text.clone()],
        });
    }
    let leading_block = |line: usize| -> Option<&Block> {
        blocks.iter().find(|b| b.leading && b.end_line + 1 == line)
    };
    let trailing_block = |line: usize| -> Option<&Block> {
        blocks.iter().find(|b| !b.leading && b.start_line == line)
    };

    let classes: Vec<(Span, String)> = nodes
        .iter()
        .filter_map(|n| match n {
            Node::ClassDef { name, span, .. } | Node::ModuleDef { name, span, .. }
                if !name.is_empty() =>
            {
                Some((*span, name.clone()))
            }
            _ => None,
        })
        .collect();

    // Class/module-level annotations: leading block above the declaration, or
    // an own-line class-level tag directly in its body (not inside a nested
    // class/module, whose own header it belongs to).
    let mut declined_classes: Vec<Span> = Vec::new();
    for (span, _) in &classes {
        let start_line = line_of(span.0);
        let leading = leading_block(start_line)
            .is_some_and(|b| b.lines.iter().any(|l| is_class_annotation_line(l)));
        let inner = comments.iter().any(|c| {
            if c.trailing || c.start <= span.0 || c.end > span.1 {
                return false;
            }
            if !is_class_annotation_line(&c.text) {
                return false;
            }
            // Exclude comments that belong to a nested class/module.
            !classes.iter().any(|(os, _)| {
                os != span
                    && span.0 <= os.0
                    && os.1 <= span.1
                    && os.0 <= c.start
                    && c.end <= os.1
            })
        });
        if leading || inner {
            declined_classes.push(*span);
        }
    }

    let in_declined_class = |span: Span| -> bool {
        declined_classes
            .iter()
            .any(|cs| cs.0 <= span.0 && span.1 <= cs.1)
    };
    let owner_of = |span: Span| -> String {
        classes
            .iter()
            .filter(|(cs, _)| cs.0 <= span.0 && span.1 <= cs.1)
            .min_by_key(|(cs, _)| cs.1.saturating_sub(cs.0))
            .map_or_else(|| "<toplevel>".to_string(), |(_, name)| name.clone())
    };

    let def_annotated = |span: Span, param_span: Option<Span>| -> bool {
        let start_line = line_of(span.0);
        if leading_block(start_line)
            .is_some_and(|b| b.lines.iter().any(|l| is_member_annotation_line(l)))
        {
            return true;
        }
        if trailing_block(start_line)
            .is_some_and(|b| b.lines.first().is_some_and(|l| is_trailing_annotation_line(l)))
        {
            return true;
        }
        if let Some((_, pe)) = param_span {
            let header_end = line_of(pe.saturating_sub(1));
            if trailing_block(header_end)
                .is_some_and(|b| b.lines.first().is_some_and(|l| is_trailing_annotation_line(l)))
            {
                return true;
            }
        }
        false
    };

    let mut declined_def_spans: Vec<Span> = Vec::new();
    let mut declined_members: Vec<(String, String)> = Vec::new();
    let push_member = |owner: String, name: String, out: &mut Vec<(String, String)>| {
        if !name.is_empty() {
            out.push((owner, name));
        }
    };

    for node in nodes {
        match node {
            Node::Definition {
                name,
                singleton_name,
                receiver_def_name,
                param_span,
                span,
                ..
            } => {
                let span = *span;
                if !(in_declined_class(span) || def_annotated(span, *param_span)) {
                    continue;
                }
                declined_def_spans.push(span);
                let owner = owner_of(span);
                for m in [name, singleton_name, receiver_def_name].into_iter().flatten() {
                    push_member(owner.clone(), m.clone(), &mut declined_members);
                }
            }
            Node::Call {
                receiver: None,
                method,
                args,
                span,
                ..
            } if matches!(method.as_str(), "attr_reader" | "attr_writer" | "attr_accessor") => {
                let span = *span;
                let start_line = line_of(span.0);
                let end_line = line_of(span.1.saturating_sub(1));
                let annotated = in_declined_class(span)
                    || leading_block(start_line)
                        .is_some_and(|b| b.lines.iter().any(|l| is_member_annotation_line(l)))
                    || trailing_block(end_line)
                        .is_some_and(|b| b.lines.first().is_some_and(|l| is_trailing_annotation_line(l)));
                if !annotated {
                    continue;
                }
                let owner = owner_of(span);
                let mut names: Vec<String> = Vec::new();
                for &arg in args {
                    let lit = match &nodes[arg.0 as usize] {
                        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => {
                            Some(value.clone())
                        }
                        _ => None,
                    };
                    if let Some(lit) = lit {
                        match method.as_str() {
                            "attr_reader" => names.push(lit),
                            "attr_writer" => names.push(format!("{lit}=")),
                            "attr_accessor" => {
                                names.push(lit.clone());
                                names.push(format!("{lit}="));
                            }
                            _ => {}
                        }
                    }
                }
                for n in names {
                    push_member(owner.clone(), n, &mut declined_members);
                }
            }
            _ => {}
        }
    }

    declined_def_spans.sort_unstable();
    declined_def_spans.dedup();
    declined_members.sort();
    declined_members.dedup();

    InlineRbsFacts {
        candidate: true,
        declined_def_spans,
        declined_members,
    }
}

fn is_disabled_magic_comment(text: &str) -> bool {
    let t = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .or_else(|| text.strip_suffix('\r'))
        .unwrap_or(text);
    t == "# rbs_inline: disabled"
}

/// `BuiltinReader::ANNOTATION_CANDIDATE = /\A#\s*(?::|\[|@(?:rbs|extrbs))/`.
fn is_annotation_candidate(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('#') else {
        return false;
    };
    let rest = rest.trim_start_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0b' | '\x0c'));
    rest.starts_with(':')
        || rest.starts_with('[')
        || rest.starts_with("@rbs")
        || rest.starts_with("@extrbs")
}

/// `RDOC_DIRECTIVE_COMMENT = /\A#:[a-z_][\w-]*:/`.
fn is_rdoc_directive(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("#:") else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first == '_') {
        return false;
    }
    for ch in chars {
        if ch == ':' {
            return true;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            continue;
        }
        return false;
    }
    false
}

/// The text after the leading `#` with its optional one-space prefix removed,
/// matching `CommentBlock`'s `# `/`#` prefix rule for `@rbs` detection, but
/// also allowing any whitespace after `#` (the candidate regex is wider).
fn after_hash(text: &str) -> &str {
    let rest = text.strip_prefix('#').unwrap_or(text);
    rest.trim_start_matches(|c: char| matches!(c, ' ' | '\t'))
}

fn has_rbs_tag(text: &str) -> bool {
    let rest = after_hash(text);
    rest.starts_with("@rbs") || rest.starts_with("@extrbs")
}

/// A leading annotation line on a member: `#: <type>` (not an RDoc
/// directive), `# @rbs …`, or `# @extrbs`.
fn is_member_annotation_line(text: &str) -> bool {
    if text.starts_with("#:") && !is_rdoc_directive(text) {
        return true;
    }
    has_rbs_tag(text)
}

/// A trailing annotation on a member: `#: <type>` (not an RDoc directive) or
/// `#[…]`. Only the `#:` spelling is used on def/attr headers in practice.
fn is_trailing_annotation_line(text: &str) -> bool {
    (text.starts_with("#:") && !is_rdoc_directive(text)) || text.starts_with("#[")
}

/// A class/module-level annotation: `@rbs generic`, `@rbs inherits`,
/// `@rbs!`, or `@rbs module-self` (not the doc-style `generic:` /
/// `inherits:` spellings).
fn is_class_annotation_line(text: &str) -> bool {
    let rest = after_hash(text);
    if rest.starts_with("@rbs!") {
        return true;
    }
    let Some(after_rbs) = rest.strip_prefix("@rbs") else {
        return false;
    };
    if !after_rbs.is_empty() && !after_rbs.starts_with(|c: char| c.is_whitespace()) {
        return false;
    }
    let tail = after_rbs.trim_start();
    for tag in ["generic", "inherits", "module-self"] {
        if let Some(rest) = tail.strip_prefix(tag) {
            if rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace()) {
                // `generic:` / `inherits:` is a doc-style parameter annotation,
                // not the class-level tag (Converter's `(?!\s*:)`).
                let after = rest.trim_start();
                if !after.starts_with(':') {
                    return true;
                }
            }
        }
    }
    false
}
