use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse};
use rigor_types::Interner;

/// 1-based (line, column) of a byte offset in `src`, matching the CLI/JSON
/// reporter and the oracle's tuple coordinates.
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

fn run_files(
    label: &str,
    rbs: Option<&str>,
    files: &[(&str, &[u8])],
    target: usize,
) -> Vec<Row> {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-explicit-self-1403-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp project dir");
    if let Some(rbs) = rbs {
        std::fs::write(dir.join("t.rbs"), rbs).expect("write sig");
    }
    for (rel, src) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("temp parent dir");
        }
        std::fs::write(path, src).expect("write source");
    }
    let index = CoreIndex::for_project(&[], std::slice::from_ref(&dir));
    let asts: Vec<_> = files.iter().map(|(_, src)| lower(&parse(src))).collect();
    let refs: Vec<&_> = asts.iter().collect();
    let source = rigor_infer::SourceIndex::build_project(&refs, &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&asts[target], &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    rows(files[target].1, diags)
}

fn run_single(label: &str, src: &[u8]) -> Vec<Row> {
    run_files(label, None, &[("a.rb", src)], 0)
}

const PNR_SUCC: &str = "possible nil receiver: `succ' is undefined on NilClass";

/// rigor-rs#1403: explicit `self.x` never binds a top-level `def x` — the
/// reference's `TopLevelDef.try_call` starts with `return nil unless
/// node.receiver.nil?` (`top_level_def.rb:62`). These rows cover every shape
/// in the issue table, with the measured v0.4.9 oracle tuple.
#[test]
fn explicit_self_skips_toplevel_def_rows_1403() {
    let silent_rows: &[(&str, &[u8])] = &[
        (
            "row1",
            b"def name = 'script'\nclass User < ApplicationRecord\n  def label = self.name.titleize\nend\n",
        ),
        (
            "row2",
            b"def admin? = true\nclass User < ApplicationRecord\n  def root\n    return 'root' if self.admin?\n  end\nend\n",
        ),
        (
            "row4",
            b"def fmt(x) = 'x'\nclass User < ApplicationRecord\n  def go\n    self.fmt(1).titleize\n  end\nend\n",
        ),
        (
            "row5a",
            b"def name = 'x'\nclass User < ApplicationRecord\n  def label = self&.name.titleize\nend\n",
        ),
        (
            "row5b",
            b"def name = 'x'\nclass User < ApplicationRecord\n  def label\n    [1].each { self.name.titleize }\n  end\nend\n",
        ),
        (
            "row5c",
            b"def name = 'x'\nmodule M\n  def label = self.name.titleize\nend\n",
        ),
        (
            "row6a",
            b"def name = 'x'\nclass User < ApplicationRecord\n  delegate :name, to: :o\n  def label = self.name.titleize\nend\n",
        ),
        (
            "row6b",
            b"def name = 'x'\nclass User < ApplicationRecord\n  def method_missing(m, *a) = nil\n  def label = self.name.titleize\nend\n",
        ),
    ];
    for (label, src) in silent_rows {
        assert_eq!(run_single(label, src), vec![], "{label}");
    }

    let row3 = b"def version = '1.0'\nclass User < ApplicationRecord\n  def go\n    c = nil\n    c = 1 if self.version\n    c.succ\n  end\nend\n";
    assert_eq!(
        run_single("row3", row3),
        vec![(CALL_POSSIBLE_NIL_RECEIVER, 6, 7, Severity::Error, PNR_SUCC.to_string())]
    );

    let row7 = b"def format(x) = 42\nclass User < ApplicationRecord\n  def go\n    self.format(1).zork\n  end\nend\n";
    assert_eq!(
        run_single("row7", row7),
        vec![(
            CALL_UNDEFINED_METHOD,
            4,
            20,
            Severity::Error,
            "undefined method `zork' for String".to_string()
        )]
    );
}

/// rigor-rs#1403: the same suppression crosses files — defs in `lib/script.rb`
/// must not answer explicit `self.*` in `app/user.rb`, and the reference's PNR
/// on `c.succ` survives.
#[test]
fn explicit_self_skips_toplevel_def_across_files_1403() {
    let defs = b"def name = 'script'\ndef admin? = true\ndef version = '1.0'\ndef fmt(x) = 'x'\n";
    let user = b"class User < ApplicationRecord\n  def label = self.name.titleize\n  def root\n    return 'root' if self.admin?\n  end\n  def go\n    c = nil\n    c = 1 if self.version\n    c.succ\n  end\n  def fmt_call = self.fmt(1).titleize\nend\n";
    let got = run_files(
        "cross",
        None,
        &[("lib/script.rb", defs), ("app/user.rb", user)],
        1,
    );
    assert_eq!(
        got,
        vec![(CALL_POSSIBLE_NIL_RECEIVER, 9, 7, Severity::Error, PNR_SUCC.to_string())]
    );
}

/// rigor-rs#1403 controls: when the class itself answers the name, the
/// project sig wins, or the definition lives in an RSpec.describe block in
/// another file, the measured reference output is unchanged.
#[test]
fn explicit_self_toplevel_def_controls_1403() {
    let own = b"def name = 'script'\nclass User < ApplicationRecord\n  def name = 'own'\n  def label = self.name.titleize\nend\n";
    assert_eq!(
        run_single("own", own),
        vec![(
            CALL_UNDEFINED_METHOD,
            4,
            25,
            Severity::Error,
            "undefined method `titleize' for \"own\"".to_string()
        )]
    );

    let attr = b"def name = 'script'\nclass User < ApplicationRecord\n  attr_reader :name\n  def label = self.name.titleize\nend\n";
    assert_eq!(run_single("attr", attr), vec![]);

    let struct_src = b"def name = 'script'\nclass User < Struct.new(:name)\n  def label = self.name.titleize\nend\n";
    assert_eq!(run_single("struct", struct_src), vec![]);

    let rspec_same = b"RSpec.describe 'x' do\n  def name = 'script'\nend\nclass User < ApplicationRecord\n  def label = self.name.titleize\nend\n";
    assert_eq!(run_single("rspec-same", rspec_same), vec![]);

    let rspec_def = b"RSpec.describe 'x' do\n  def name = 'script'\nend\n";
    let user = b"class User < ApplicationRecord\n  def label = self.name.titleize\nend\n";
    assert_eq!(
        run_files("rspec-other", None, &[("lib/spec_helper.rb", rspec_def), ("a.rb", user)], 1),
        vec![]
    );

    let sig_src = b"def one = 'script'\nclass W\n  def go\n    self.one.zork\n  end\nend\n";
    assert_eq!(
        run_files(
            "sig",
            Some("class W\n  def one: () -> Integer\nend\n"),
            &[("a.rb", sig_src)],
            0
        ),
        vec![(
            CALL_UNDEFINED_METHOD,
            4,
            14,
            Severity::Error,
            "undefined method `zork' for Integer".to_string()
        )]
    );
}

/// rigor-rs#1403 must-still-fire controls: the implicit spelling still binds a
/// top-level def in the same file, on both the call and predicate paths.
#[test]
fn implicit_toplevel_def_controls_still_fire_1403() {
    let implicit_name = b"def name = 'script'\nclass User < ApplicationRecord\n  def label = name.titleize\nend\n";
    assert_eq!(
        run_single("implicit-name", implicit_name),
        vec![(
            CALL_UNDEFINED_METHOD,
            3,
            20,
            Severity::Error,
            "undefined method `titleize' for \"script\"".to_string()
        )]
    );

    let implicit_fmt = b"def fmt(x) = 'x'\nclass User < ApplicationRecord\n  def go\n    fmt(1).titleize\n  end\nend\n";
    assert_eq!(
        run_single("implicit-fmt", implicit_fmt),
        vec![(
            CALL_UNDEFINED_METHOD,
            4,
            12,
            Severity::Error,
            "undefined method `titleize' for \"x\"".to_string()
        )]
    );

    let implicit_format = b"def format(x) = 42\nclass User < ApplicationRecord\n  def go\n    format(1).zork\n  end\nend\n";
    assert_eq!(
        run_single("implicit-format", implicit_format),
        vec![(
            CALL_UNDEFINED_METHOD,
            4,
            15,
            Severity::Error,
            "undefined method `zork' for 42".to_string()
        )]
    );

    let implicit_admin = b"def admin? = true\nclass User < ApplicationRecord\n  def root\n    return 'root' if admin?\n  end\nend\n";
    assert_eq!(
        run_single("implicit-admin", implicit_admin),
        vec![(
            FLOW_ALWAYS_TRUTHY_CONDITION,
            4,
            22,
            Severity::Warning,
            "condition is always truthy (the surrounding flow proves it folds to a constant)"
                .to_string()
        )]
    );

    let implicit_version = b"def version = '1.0'\nclass User < ApplicationRecord\n  def go\n    c = nil\n    c = 1 if version\n    c.succ\n  end\nend\n";
    assert_eq!(
        run_single("implicit-version", implicit_version),
        vec![(
            FLOW_ALWAYS_TRUTHY_CONDITION,
            5,
            14,
            Severity::Warning,
            "condition is always truthy (the surrounding flow proves it folds to a constant)"
                .to_string()
        )]
    );
}

/// rigor-rs#1403 follow-on: explicit `self.format`/`sprintf`/`String`/
/// `Integer`/`Float` skip the top-level def and answer the conversion's
/// nominal class (the reference's RBS fallback after KernelDispatch declines
/// on the top-level shadow), while `self.p`/`self.pp` stay silent.
#[test]
fn explicit_self_conversion_nominal_fallback_1403() {
    let cases: &[(&str, &[u8], usize, usize, &str)] = &[
        (
            "format",
            b"def format(x) = 42\nclass Q\n  def go\n    self.format('%d', 1).zork\n  end\nend\n",
            4,
            26,
            "undefined method `zork' for String",
        ),
        (
            "sprintf",
            b"def sprintf(x) = 42\nclass Q\n  def go\n    self.sprintf('%d', 1).zork\n  end\nend\n",
            4,
            27,
            "undefined method `zork' for String",
        ),
        (
            "String",
            b"def String(x) = 42\nclass Q\n  def go\n    self.String(1).zork\n  end\nend\n",
            4,
            20,
            "undefined method `zork' for String",
        ),
        (
            "Integer",
            b"def Integer(x) = 42\nclass Q\n  def go\n    self.Integer('1').zork\n  end\nend\n",
            4,
            23,
            "undefined method `zork' for Integer",
        ),
        (
            "Float",
            b"def Float(x) = 42\nclass Q\n  def go\n    self.Float(1).zork\n  end\nend\n",
            4,
            19,
            "undefined method `zork' for Float",
        ),
    ];
    for (label, src, line, col, message) in cases {
        assert_eq!(
            run_single(label, src),
            vec![(
                CALL_UNDEFINED_METHOD,
                *line,
                *col,
                Severity::Error,
                message.to_string()
            )],
            "{label}"
        );
    }

    for (label, src) in [
        (
            "p",
            b"def p(x) = 'x'\nclass Q\n  def go\n    self.p(1).zork\n  end\nend\n".as_slice(),
        ),
        (
            "pp",
            b"def pp(x) = 'x'\nclass Q\n  def go\n    self.pp(1).zork\n  end\nend\n".as_slice(),
        ),
    ] {
        assert_eq!(run_single(label, src), vec![], "{label}");
    }
}
