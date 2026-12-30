//! rigor-rs issue #1478 (v0.5.1 Phase 2.10) — full-tuple regression tests
//! encoding the measured v0.4.9 / v0.5.1 / port outputs for fixture 122, the
//! 32-row probe matrix and the reduced fixture-122 shapes.
//!
//! At the `v0.4.9` pin the port is a strict subset: the five fixture-122 rows
//! (157/196/206/297/323) and the probe retractions are disclosed coverage
//! loss. Rows 08/09/19 are pre-existing port gaps (project `call.wrong-arity`
//! and the symbol-equality fold) unrelated to this slice.

use super::*;
use rigor_index::CoreIndex;
use rigor_parse::{lower, parse_bounded};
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

fn run_single(label: &str, src: &[u8]) -> (i32, Vec<Row>) {
    let dir = std::env::temp_dir().join(format!(
        "rigor-rules-mixin-marks-1478-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp project dir");
    std::fs::write(dir.join("a.rb"), src).expect("write source");
    let index = CoreIndex::new();
    let ast = lower(&parse_bounded(src).expect("test source within depth bound"));
    let source = rigor_infer::SourceIndex::build_project(&[&ast], &index);
    let mut interner = Interner::new();
    let diags = analyze_with_source(&ast, &mut interner, &index, &source);
    let _ = std::fs::remove_dir_all(&dir);
    let exit = if diags.iter().any(|d| d.severity == Severity::Error) {
        1
    } else {
        0
    };
    (exit, rows(src, diags))
}

fn assert_rows(
    label: &str,
    src: &[u8],
    expected: &[(&'static str, usize, usize, Severity, &str)],
    exit: i32,
) {
    let (got_exit, got) = run_single(label, src);
    let want: Vec<Row> = expected
        .iter()
        .map(|(r, l, c, s, m)| (*r, *l, *c, *s, m.to_string()))
        .collect();
    assert_eq!(
        got_exit, exit,
        "{label}: exit code\n got: {got:?}\nwant: {want:?}"
    );
    assert_eq!(got, want, "{label}: diagnostic rows");
}

#[test]
fn fixture_122_matches_v051_14_rows() {
    // v0.4.9: 19 rows (all five targets present); v0.5.1: 14 rows (targets
    // 157, 196, 206, 297, 323 absent). Port matches v0.5.1 byte for byte.
    let src = include_bytes!("../../../harness/corpus/122_definer_resolution_v041.rb");
    let expected: &[(&'static str, usize, usize, Severity, &str)] = &[
        ("def.override-visibility-reduced", 25, 7, Severity::Warning, "visibility of `m1' reduced from public to private (overrides OvBase1#m1); breaks substitutability"),
        ("def.override-visibility-reduced", 79, 7, Severity::Warning, "visibility of `m4a' reduced from public to private (overrides OvMf4a#m4a); breaks substitutability"),
        ("call.undefined-method", 247, 16, Severity::Error, "undefined method `upcase' for 1"),
        ("call.undefined-method", 252, 16, Severity::Error, "undefined method `upcase' for 1"),
        ("call.undefined-method", 257, 16, Severity::Error, "undefined method `upcase' for 1"),
        ("call.undefined-method", 263, 16, Severity::Error, "undefined method `upcase' for 1"),
        ("call.undefined-method", 269, 16, Severity::Error, "undefined method `upcase' for 1"),
        ("call.undefined-method", 277, 16, Severity::Error, "undefined method `upcase' for 1"),
        ("def.override-visibility-reduced", 311, 7, Severity::Warning, "visibility of `fb' reduced from public to private (overrides FkTiming#fb); breaks substitutability"),
        ("def.override-visibility-reduced", 363, 7, Severity::Warning, "visibility of `gm' reduced from public to private (overrides GrA#gm); breaks substitutability"),
        ("def.override-visibility-reduced", 374, 7, Severity::Warning, "visibility of `gm' reduced from public to private (overrides GrA#gm); breaks substitutability"),
        ("def.override-visibility-reduced", 382, 7, Severity::Warning, "visibility of `gm' reduced from public to private (overrides GrA#gm); breaks substitutability"),
        ("def.override-visibility-reduced", 394, 7, Severity::Warning, "visibility of `gm' reduced from public to private (overrides GrA#gm); breaks substitutability"),
        ("def.override-visibility-reduced", 409, 7, Severity::Warning, "visibility of `gm' reduced from public to private (overrides GrA#gm); breaks substitutability"),
    ];
    assert_rows("fixture-122", src, expected, 1);
}

#[test]
fn probe_matrix_matches_v051_rows() {
    // 01_class_mixed_prepend_local
    assert_rows("01_class_mixed_prepend_local", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nk = Page\nk.prepend(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 02_control_prepend_unrelated_name
    assert_rows("02_control_prepend_unrelated_name", "\nmodule Loud\n  def other = 1\nend\nclass Page\n  def greet = 1\nend\nk = Page\nk.prepend(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 10, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 03_class_mixed_include_local
    assert_rows("03_class_mixed_include_local", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nk = Page\nk.include(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 04_class_eval_include_local_negative
    assert_rows("04_class_eval_include_local_negative", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nk = Page\nk.class_eval { include Loud }\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 10, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 05_override_visibility_prepend_local
    assert_rows("05_override_visibility_prepend_local", "\nmodule Loud\n  def greet = 1\nend\nclass Base\n  def greet = 1\nend\nclass Sub < Base\n  private\n  def greet = 2\nend\nk = Sub\nk.prepend(Loud)\n".as_bytes(), &[], 0);
    // 06_control_override_unrelated_name
    assert_rows("06_control_override_unrelated_name", "\nmodule Loud\n  def other = 1\nend\nclass Base\n  def greet = 1\nend\nclass Sub < Base\n  private\n  def greet = 2\nend\nk = Sub\nk.prepend(Loud)\n".as_bytes(), &[
        ("def.override-visibility-reduced", 10, 7, Severity::Warning, "visibility of `greet' reduced from public to private (overrides Base#greet); breaks substitutability"),
    ], 0);
    // 07_object_extend_wrong_arity
    assert_rows("07_object_extend_wrong_arity", "\nmodule Loud\n  def greet(x) = x\nend\nclass Item\n  def greet = 1\nend\nitem = Item.new\nitem.extend(Loud)\nItem.new.greet(1)\n".as_bytes(), &[], 0);
    // 08_control_extend_unrelated_method
    assert_rows("08_control_extend_unrelated_method", "\nmodule Loud\n  def other(x) = x\nend\nclass Item\n  def greet = 1\nend\nitem = Item.new\nitem.extend(Loud)\nItem.new.greet(1)\n".as_bytes(), &[], 0);
    // 09_control_no_extend_wrong_arity
    assert_rows("09_control_no_extend_wrong_arity", "\nmodule Loud\n  def greet(x) = x\nend\nclass Item\n  def greet = 1\nend\nItem.new.greet(1)\n".as_bytes(), &[], 0);
    // 10_included_hook_param_reached
    assert_rows("10_included_hook_param_reached", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.included(base)\n    base.prepend(Loud)\n  end\nend\nclass Page\n  def greet = 1\nend\nclass Holder\n  include T\nend\nk = Page\nk.include(T)\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 11_control_hook_named_class_unreached
    assert_rows("11_control_hook_named_class_unreached", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.included(base)\n    base.prepend(Loud)\n  end\nend\nclass Page\n  def greet = 1\nend\nclass Holder\n  include T\nend\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 16, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 12_hook_called_by_name
    assert_rows("12_hook_called_by_name", "\nmodule Loud\n  def greet = 1\nend\nmodule Hooked\n  def self.included(base) = base.prepend(Loud)\nend\nclass Page\n  def greet = 1\nend\nHooked.included(Page)\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 13_hook_rebound_param_unconditional
    assert_rows("13_hook_rebound_param_unconditional", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.extended(base)\n    base = Page\n    base.prepend(Loud)\n  end\nend\nclass Page\n  def greet = 1\nend\nclass Holder\n  extend T\nend\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 14_control_hook_plain_param_unreached
    assert_rows("14_control_hook_plain_param_unreached", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.extended(base)\n    base.prepend(Loud)\n  end\nend\nclass Page\n  def greet = 1\nend\nclass Holder\n  extend T\nend\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 16, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 15_hook_escape_constant_value
    assert_rows("15_hook_escape_constant_value", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.extended(base) = base.prepend(Loud)\nend\nU = T\nclass Page\n  def greet = 1\nend\nclass Holder\n  extend T\nend\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 16_control_hook_not_escaped
    assert_rows("16_control_hook_not_escaped", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.extended(base) = base.prepend(Loud)\nend\nclass Page\n  def greet = 1\nend\nclass Holder\n  extend T\nend\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 14, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 17_class_reached_any_fixture122_mechanism
    assert_rows("17_class_reached_any_fixture122_mechanism", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.included(base)\n    base.prepend(Loud)\n  end\nend\nclass Page\n  def greet = 1\nend\nclass Ty9e\n  include(ENV[\"X\"] ? Comparable : Comparable)\n  def t9e = 1\nend\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 18_control_constant_include_no_reach_any
    assert_rows("18_control_constant_include_no_reach_any", "\nmodule Loud\n  def greet = 1\nend\nmodule T\n  def self.included(base)\n    base.prepend(Loud)\n  end\nend\nclass Page\n  def greet = 1\nend\nclass Ty9e\n  include Comparable\n  def t9e = 1\nend\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 17, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 19_same_definer_discharge_keeps_fold
    assert_rows("19_same_definer_discharge_keeps_fold", "\nmodule D\n  def greet = :d\nend\nmodule L\n  include D\nend\nclass X\n  include D\n  def run = greet\nend\nk = X\nk.prepend(L)\nputs 'fold' if X.new.run == :x\n".as_bytes(), &[], 0);
    // 20_same_definer_non_inert_declines
    assert_rows("20_same_definer_non_inert_declines", "\nmodule D\n  def greet = :d\nend\nmodule L\n  include D\n  attr_accessor :greet\nend\nclass X\n  include D\n  def run = greet\nend\nk = X\nk.prepend(L)\nputs 'fold' if X.new.run == :x\n".as_bytes(), &[], 0);
    // 21_value_use_declines
    assert_rows("21_value_use_declines", "\nmodule D\n  def greet = :d\nend\nmodule L\n  include D\nend\nclass X\n  include D\n  def run = greet\nend\nk = X\nk.prepend(L)\nU = L\nputs 'fold' if X.new.run == :x\n".as_bytes(), &[], 0);
    // 22_concern_inert_dsl_keeps_fold
    assert_rows("22_concern_inert_dsl_keeps_fold", "\nmodule Conc\n  extend ActiveSupport::Concern\n  class_methods do\n    def cm = :loud\n  end\n  included do\n    validates :x\n  end\nend\nclass Page\n  def greet = 1\nend\nk = Page\nk.include(Conc)\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 16, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 23_concern_included_macro_declines
    assert_rows("23_concern_included_macro_declines", "\nmodule Conc\n  extend ActiveSupport::Concern\n  included do\n    has_many :others\n  end\nend\nclass Page\n  def greet = 1\nend\nk = Page\nk.include(Conc)\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 24_anonymous_class_block_prepend
    assert_rows("24_anonymous_class_block_prepend", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nk = Class.new(Page) { |c| c.prepend(Loud) }\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 25_constant_alias_prepend
    assert_rows("25_constant_alias_prepend", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nK = Page\nK.prepend(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[], 0);
    // 26_control_alias_unrelated_name
    assert_rows("26_control_alias_unrelated_name", "\nmodule Loud\n  def other = 1\nend\nclass Page\n  def greet = 1\nend\nK = Page\nK.prepend(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 10, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 27_literal_receiver_negative
    assert_rows("27_literal_receiver_negative", "\nclass Page\n  def greet = 1\nend\ns = \"x\"\ns.prepend(\"y\")\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 7, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 28_singleton_class_of_constructed_object
    assert_rows("28_singleton_class_of_constructed_object", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nx = Page.new\nx.singleton_class.prepend(Loud)\nx.greet.upcase\n".as_bytes(), &[], 0);
    // 29_control_object_new_singleton_unrelated
    assert_rows("29_control_object_new_singleton_unrelated", "\nmodule Loud\n  def greet = 1\nend\nclass Page\n  def greet = 1\nend\nx = Object.new\nx.singleton_class.prepend(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 10, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 30_extend_object_does_not_silence_undefined
    assert_rows("30_extend_object_does_not_silence_undefined", "\nmodule Loud\n  def greet = \"s\"\nend\nclass Page\n  def greet = 1\nend\no = Object.new\no.extend(Loud)\nPage.new.greet.upcase\n".as_bytes(), &[
        ("call.undefined-method", 10, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
    // 31_singleton_class_prepend_class_side
    assert_rows("31_singleton_class_prepend_class_side", "module Loud\n  def cm = 1\nend\nclass Page\n  def self.cm = 1\nend\nk = Page\nk.singleton_class.prepend(Loud)\nPage.cm.upcase\n".as_bytes(), &[], 0);
    // 32_control_instance_cm_no_mark
    assert_rows("32_control_instance_cm_no_mark", "module Loud\n  def cm = 1\nend\nclass Page\n  def self.cm = 1\nend\nk = Page\nk.singleton_class.prepend(Loud)\nPage.new.cm.upcase\n".as_bytes(), &[], 0);
}

#[test]
fn reduced_fixture_122_shapes() {
    // 2a_hook_host_nonconst_arg_silent_v051
    assert_rows("2a_hook_host_nonconst_arg_silent_v051", "module OvMod7\n  private\n  def m7 = 0\nend\nmodule OvHook7\n  def self.included(base) = base.include(OvMod7)\nend\nclass OvBase7\n  def m7 = 0\nend\nclass OvSub8 < OvBase7\n  include Comparable\n  private\n  def m7 = 2\nend\nclass Z\n  include(ENV[\"X\"] ? OvPre7 : Comparable)\nend\n".as_bytes(), &[], 0);
    // 2b_control_listed_module_lacks_name_fires
    assert_rows("2b_control_listed_module_lacks_name_fires", "module OvMod7\n  def z = 0\nend\nmodule OvHook7\n  def self.included(base) = base.include(OvMod7)\nend\nclass OvBase7\n  def m7 = 0\nend\nclass OvSub8 < OvBase7\n  include Comparable\n  private\n  def m7 = 2\nend\nclass Z\n  include(ENV[\"X\"] ? OvPre7 : Comparable)\nend\n".as_bytes(), &[
        ("def.override-visibility-reduced", 13, 7, Severity::Warning, "visibility of `m7' reduced from public to private (overrides OvBase7#m7); breaks substitutability"),
    ], 0);
    // 3a_fork_with_mark_silent_v051
    assert_rows("3a_fork_with_mark_silent_v051", "module FkHelper\n  def fa = 1\nend\nmodule FkVerify\n  include FkHelper\nend\nclass FkApp\n  include FkHelper\nend\nclass FkCtl < FkApp\n  include FkVerify\n  private\n  def fa = 2\nend\nmodule Other\n  def z = 1\nend\nk = FkApp\nk.prepend(Other)\n".as_bytes(), &[], 0);
    // 3b_control_fork_without_mark_fires
    assert_rows("3b_control_fork_without_mark_fires", "module FkHelper\n  def fa = 1\nend\nmodule FkVerify\n  include FkHelper\nend\nclass FkApp\n  include FkHelper\nend\nclass FkCtl < FkApp\n  include FkVerify\n  private\n  def fa = 2\nend\n".as_bytes(), &[
        ("def.override-visibility-reduced", 13, 7, Severity::Warning, "visibility of `fa' reduced from public to private (overrides FkHelper#fa); breaks substitutability"),
    ], 0);
    // 4a_listed_module_retracts_undefined_method
    assert_rows("4a_listed_module_retracts_undefined_method", "module TyMod9\n  def t9d = 1\n  def t9f = 1\nend\nmodule TyHook10\n  def self.included(base)\n    base.include(TyMod9)\n  end\nend\nclass Ty9d\n  send(:include, TyMod9)\n  def t9d = 1\nend\nclass Ty9e\n  include(ENV[\"X\"] ? TyMod9 : Comparable)\nend\nTy9d.new.t9d.upcase\n".as_bytes(), &[], 0);
    // 4b_control_other_name_still_fires
    assert_rows("4b_control_other_name_still_fires", "module TyMod9\n  def t9d = 1\n  def t9f = 1\nend\nmodule TyHook10\n  def self.included(base)\n    base.include(TyMod9)\n  end\nend\nclass Ty9d\n  send(:include, TyMod9)\n  def other = 1\nend\nclass Ty9e\n  include(ENV[\"X\"] ? TyMod9 : Comparable)\nend\nTy9d.new.other.upcase\n".as_bytes(), &[
        ("call.undefined-method", 17, 16, Severity::Error, "undefined method `upcase' for 1"),
    ], 1);
}
