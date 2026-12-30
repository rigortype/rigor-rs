//! rigor-rs#1465 — N9 inline-RBS decline at the v0.4.9 pin.
//!
//! At the pin the reference reads no inline annotations, so every annotated
//! row below is a disclosed coverage loss: the port treats the annotated
//! member as declared-but-unread (return `Dynamic`, no arity/argument/nil
//! contract) and stays silent, while unannotated members, `# rbs_inline:
//! disabled` files and RDoc `#:nodoc:` comments keep today's behavior.

use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

fn line_col(src: &[u8], offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for &b in &src[..offset] {
        if b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

type Row = (&'static str, usize, usize, Severity, String);

fn rows(src: &[u8], diags: Vec<Diagnostic>) -> Vec<Row> {
    diags
        .into_iter()
        .map(|d| {
            let (line, col) = line_col(src, d.start_offset);
            (d.rule_id, line, col, d.severity, d.message)
        })
        .collect()
}

fn run(src: &[u8]) -> (Vec<Row>, i32) {
    let ast = lower(&parse(src));
    let index = CoreIndex::new();
    let refs = [&ast];
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let exit = if diags.iter().any(|d| d.severity == Severity::Error) { 1 } else { 0 };
    (rows(src, diags), exit)
}

fn assert_silent(src: &[u8]) {
    let (got, exit) = run(src);
    assert_eq!(exit, 0, "expected exit 0, got rows {got:?}");
    assert!(got.is_empty(), "expected silent, got {got:?}");
}

fn undefined_nope(line: usize, col: usize, recv: &str) -> Row {
    (
        CALL_UNDEFINED_METHOD,
        line,
        col,
        Severity::Error,
        format!("undefined method `nope' for {recv}"),
    )
}

#[test]
fn declined_annotated_members_are_silent_where_v049_reference_fires() {
    // v0.4.9 reference: (call.undefined-method, 5, 11, error,
    // "undefined method `nope' for 1"), exit 1.
    assert_silent(
        b"class Foo\n  #: () -> untyped\n  def a = 1\nend\nFoo.new.a.nope\n",
    );

    // v0.4.9 reference: (call.undefined-method, 7, 14, error,
    // "undefined method `nope' for \"1\""), exit 1.
    assert_silent(
        b"class Foo\n  # @rbs x: Integer\n  # @rbs return: String\n  def b(x) = x.to_s\nend\nFoo.new.b(\"s\")\nFoo.new.b(1).nope\n",
    );

    // v0.4.9 reference: (call.undefined-method, 4, 9, error,
    // "undefined method `nope' for \"1\""), exit 1 (already a port gap).
    assert_silent(
        b"#: (Integer) -> String\ndef conv(x) = x.to_s\nconv(\"s\")\nconv(1).nope\n",
    );

    // Class-level annotations decline the whole class (v0.4.9 reference fires
    // `nope' for 1 on each class, exit 1).
    for tag in [
        "# @rbs generic T",
        "# @rbs inherits Object",
        "# @rbs! type embedded = Integer",
    ] {
        let src = format!(
            "{tag}\nclass Box\n  def a = 1\n  def b = 2\nend\nBox.new.a.nope\nBox.new.b.nope\n"
        );
        assert_silent(src.as_bytes());
    }
    assert_silent(
        b"# @rbs module-self Kernel\nmodule Box\n  def a = 1\nend\nBox.new.a.nope\n",
    );
}

#[test]
fn already_silent_annotation_rows_stay_silent() {
    // v0.4.9 reference: silent, exit 0.
    assert_silent(
        b"class Foo\n  #: () -> Integer\n  def a = \"s\"\nend\nFoo.new.a.succ\nFoo.new.a.upcase\n",
    );
    // v0.4.9 reference: silent, exit 0 (attr trailing annotation).
    assert_silent(
        b"class Bar\n  attr_reader :name #: String?\n  def initialize = @name = \"x\"\nend\nBar.new.name.upcase\n",
    );
}

#[test]
fn must_still_fire_controls_match_the_v049_reference_tuples() {
    // Unannotated file: v0.4.9 reference (call.undefined-method, 4, 11, error,
    // "undefined method `nope' for 1"), exit 1.
    let src = b"class Baz\n  def a = 1\nend\nBaz.new.a.nope\n";
    let (got, exit) = run(src);
    assert_eq!(exit, 1);
    assert_eq!(got, vec![undefined_nope(4, 11, "1")]);

    // `# rbs_inline: disabled` opts the file out: v0.4.9 reference
    // (call.undefined-method, 6, 11, error, "undefined method `nope' for 1"),
    // exit 1.
    let src = b"# rbs_inline: disabled\nclass Foo\n  #: () -> untyped\n  def a = 1\nend\nFoo.new.a.nope\n";
    let (got, exit) = run(src);
    assert_eq!(exit, 1);
    assert_eq!(got, vec![undefined_nope(6, 11, "1")]);

    // Sibling in a candidate file: only the annotated member declines.
    let src = b"class Foo\n  #: () -> untyped\n  def a = 1\n  def b = 2\nend\nFoo.new.a.nope\nFoo.new.b.nope\n";
    let (got, exit) = run(src);
    assert_eq!(exit, 1);
    assert_eq!(got, vec![undefined_nope(7, 11, "2")]);

    // Plain comments and RDoc directives are not annotations.
    let src = b"class Foo\n  # :nodoc:\n  def a = 1\n  #:nodoc:\n  def b = 2\nend\nFoo.new.a.nope\nFoo.new.b.nope\n";
    let (got, exit) = run(src);
    assert_eq!(exit, 1);
    assert_eq!(got, vec![undefined_nope(7, 11, "1"), undefined_nope(8, 11, "2")]);

    let src = b"class Foo\n  def a #:nodoc:\n    1\n  end\nend\nFoo.new.a.nope\n";
    let (got, exit) = run(src);
    assert_eq!(exit, 1);
    assert_eq!(got, vec![undefined_nope(6, 11, "1")]);
}
