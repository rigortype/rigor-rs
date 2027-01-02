//! Parsing (ADR-0003) + lowering to an owned, `NodeId`-indexed AST (ADR-0012).
//!
//! Verified in the spike: the official `ruby-prism` binding builds offline
//! (libprism via clang) and exposes comments + precise node spans + error
//! recovery. Lowering the borrowed Prism tree into owned nodes (to free
//! inference from the parse-buffer lifetime) is TODO.
#![allow(dead_code)]

pub use ruby_prism;

pub mod ast;
/// The analysis depth bound (rigor-rs#412): [`parse_bounded`].
pub mod depth;
pub use depth::{parse_bounded, TooDeep, ANALYSIS_STACK_BYTES, MAX_NESTING_DEPTH};
/// The `SHAPE_MUTATORS` name tables — shared between the lowering-time
/// `OperandEffects` gate (`ast::operand_effects`, rigor-rs#361) and
/// `rigor-infer`'s flow analysis.
pub mod mutators;
/// Generated selector tables resolved from the reference's
/// `Rigor::Effects::ObjectEffects` projections (`harness/vendor_effects.py`).
pub mod chain_read_tables;
pub mod object_effects_tables;
/// ADR-17 — the `pre_eval:` scanner (`ProjectPatchedScanner`'s walk).
pub mod pre_eval;
/// Shared line-start table (rigor-rs#642): one scan, O(log lines) per offset.
pub mod line_index;
pub use line_index::LineIndex;

pub use ast::{
    lower, lower_with_key, AncestryFacts, BlockParamKind, ConstName, NameNode, NameTrie, EnvelopeMark, GATED_FEATURES, HookExtendKind, MixinSide, OpenNamesMark, UnpositionedMixin, MIXIN_WILDCARD, MIXIN_UNNAMED, ConstElementStep, ConstMutation, ConstWrite, ConstWriteHashKey, ConstWriteLiteral, ElementReadStep, FileKey, HashKey, HashKeyTag,
    Compound, HandOff, HandOffArg, HandOffKind, IndexTargetKey, IndexWrites, IvarWrite, JumpKind, LoopKind, LoweredAst, MethodBody, MultiTarget, MultiTargets, Node,
    NodeId, OpWriteKind, ParamShape, RebindFacts, RebindReceiver, RebindSite, REBIND_METHOD_OBJECT_CALLS, RescueClause, RescueReference,
    Span, StatementsKind, Visibility,
};
pub use ast::constant_path;
pub use ast::constant_path::{
    declaration_prefix, declaration_prefix_of, pushed_nesting, pushed_nesting_of, qualified_name,
    qualified_name_or_nil, render, rooted, self_anchored, LoweredConstantPath,
};

/// K4 (rigor-rs#1184, epic #1180, cluster `const`): whether the
/// declaration-site censuses key a `::`-rooted header by its re-anchored
/// name — `Source::ConstantPath.declaration_prefix`'s reset — instead of
/// the enclosing lexical peel.
///
/// ON (the default), the censuses whose consumers are METHOD / ancestry
/// tables — the override-class rows (their `qualified` key, includes and
/// nested rows) and the fold-def owner (`rigor-infer/src/source_index`) —
/// file `class ::Rooted` written inside `module Outer` under `Rooted`. The
/// K1 nesting table (`rigor-infer::const_resolver::nesting`) keeps `Outer`
/// on the recorded `Module.nesting` ladder. OFF is master's pre-switch
/// behaviour (the lexical peel).
///
/// The censuses a constant READ consults follow the same reset under
/// [`DECL_SITE_NESTING_CONST_SWITCH`], flipped ON with the K5 read ladder
/// (#1185).
///
/// The reference has no flag: it is declaration-site everywhere
/// (`decl_body_context`, `scope_indexer.rb:13475`). The flag exists for the
/// cluster's switch contract (#1069): a switch that fails review twice
/// lands with it off.
pub const DECL_SITE_NESTING_SWITCH: bool = true;

/// K4/K5 (rigor-rs#1184/#1185): the rooted-header reset for the censuses a
/// constant READ consults — the constant-write and mutation censuses
/// (`ast::constants`) and the C5 literal harvest
/// (`rigor-infer/src/source_index/constants.rs`). ON with the K5 read
/// ladder: writes inside `module Outer; class ::Rooted` key as `Rooted::K`,
/// and the resolver walks `[Rooted, Outer]` so those reads (and the Outer
/// rung) still resolve.
///
/// The use-site candidate chain (`collect_lexical_scopes`) stays the flat
/// peel for K6 callers. ConstantRead uses [`LEXICAL_CONST_READ_SWITCH`].
pub const DECL_SITE_NESTING_CONST_SWITCH: bool = true;

/// K5 (rigor-rs#1185, epic #1180): route the `ConstantRead` consumers (C1
/// shadow, C5 literal, qualified literal, typed-write consult) through K1's
/// `ConstantResolver` — recorded `Module.nesting`, rooted short-circuit to
/// the top-level candidate alone, compact vs deep spelling, and the
/// relative-path rung+name walk. ON by default. A switch that fails review
/// twice lands with it off (#1069).
pub const LEXICAL_CONST_READ_SWITCH: bool = true;

/// Parse Ruby source with Prism. The borrowed result is lowered into an owned,
/// `NodeId`-indexed AST ([`ast::lower`]) before inference (ADR-0012).
pub fn parse(source: &[u8]) -> ruby_prism::ParseResult<'_> {
    ruby_prism::parse(source)
}

/// Whether `source` is actually an ERB template (a Rails generator
/// `templates/foo.rb` using `<%= … %>`), not Ruby — in which case Prism's
/// error recovery yields a garbage AST that the structural rules over-fire on.
/// The analysis pipeline skips such files entirely, matching the reference's
/// `ErbTemplateDetector`.
///
/// Detection mirrors the reference EXACTLY (byte-level): any `%>` closing marker
/// proves it. `%>` cannot occur in valid Ruby — `%` is a binary operator that
/// needs a right operand, never `>`. Mirroring the exact heuristic keeps parity
/// even on its imperfections (a `%>` inside a string makes BOTH tools skip).
#[must_use]
pub fn looks_like_erb_template(source: &[u8]) -> bool {
    source.windows(2).any(|w| w == b"%>")
}

/// Collect each comment as `(start_line /* 1-based */, start_offset, comment_text)`.
///
/// Used by in-source diagnostic suppression (`# rigor:disable` /
/// `# rigor:disable-file`) AND the `suppression.unknown-rule` / `suppression.empty`
/// surveillance rules: the rules crate scans the returned text for the suppression
/// directives, the line number scopes a line-level disable to its source line, and
/// `start_offset` (the absolute byte offset of the comment's `#`) is the anchor a
/// suppression diagnostic keys on — the CLI resolves it to `(line, column)` the
/// same way it does every other diagnostic, so the column matches the reference's
/// `comment.location.start_column + 1` on ASCII.
///
/// Prism's `Location` exposes only a start byte offset (no 1-based line), so the
/// line is derived from [`LineIndex`] — the same table the lowering builder
/// already computed (rigor-rs#642). `source` MUST be the same byte slice that
/// was parsed, and `lines` MUST have been built from it. The comment text is
/// the verbatim `# ...` source slice, lossily decoded from UTF-8 (invalid bytes
/// become the replacement character — the directives are ASCII, so this never
/// drops them).
///
/// Total and panic-free: a malformed comment offset is clamped to the source
/// length, and the empty/inverted range that `as_slice` would panic on is
/// guarded.
#[must_use]
pub fn comment_lines(
    result: &ruby_prism::ParseResult<'_>,
    source: &[u8],
    lines: &LineIndex,
) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    for comment in result.comments() {
        // `=begin … =end` embedded documents are ignored by the reference —
        // their text is one big comment, and a `# rigor:disable` inside is
        // never a directive (rigor-rs#461).
        if comment.type_() == ruby_prism::CommentType::EmbDocComment {
            continue;
        }
        let loc = comment.location();
        let start = loc.start_offset().min(source.len());
        let end = loc.end_offset().min(source.len());
        // Guard the empty/inverted range that `as_slice` would panic on.
        let text = if end > start {
            String::from_utf8_lossy(&source[start..end]).into_owned()
        } else {
            String::new()
        };
        out.push((lines.line(start), start, text));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::looks_like_erb_template;

    #[test]
    fn erb_template_detected_by_closing_marker() {
        // A `%>` closing marker proves an ERB template (cannot occur in Ruby).
        assert!(looks_like_erb_template(b"class <%= @name %> < Base\nend\n"));
        assert!(looks_like_erb_template(b"<% if x -%>\nrequire 'y'\n<% end -%>\n"));
        // Plain Ruby (including a lone `%` modulo op) is not a template.
        assert!(!looks_like_erb_template(b"x = 5 % 2\nputs x\n"));
        assert!(!looks_like_erb_template(b"class Foo\n  def bar; end\nend\n"));
        assert!(!looks_like_erb_template(b""));
    }
}

