use super::*;

/// Issue #169: the vendored `ruby-rbs-sys` (rbs 4.0.2's C parser plus
/// ruby/rbs#3082) lexes a name that opens with a non-ASCII character as
/// `tNONASCIIIDENT`, which rbs 4.2.0 accepts for method, parameter and ivar
/// names. Before the backport, the whole file failed to parse and declared
/// nothing.
#[test]
fn non_ascii_method_param_and_ivar_names_parse() {
    for src in [
        "class Foo\n  def été: () -> Integer\nend\n",
        "class Foo\n  @été: Integer\nend\n",
        "class Foo\n  def m: (Integer ñ) -> void\nend\n",
        "class Foo\n  def ñ!: () -> String\nend\n",
        "class Foo\n  attr_reader ü: String\nend\n",
        "class Foo\n  def m: (*Integer ä, ñ: Integer, **String ö) -> void\nend\n",
        "class Foo\n  def m: () -> :été\nend\n",
        // ASCII-led names that continue outside ASCII.
        "class Foo\n  def aé: () -> void\nend\n",
    ] {
        assert!(
            ruby_rbs::node::parse(src).is_ok(),
            "rbs 4.2.0 accepts: {src}"
        );
    }
}

/// rbs 4.2.0 still rejects a non-ASCII-led class, module, constant or
/// type-alias name, because their kind is read off the case of the first
/// character. The reference quarantines such a file, so it must not parse
/// here either.
#[test]
fn non_ascii_class_and_constant_names_are_rejected() {
    for src in [
        "class Été\nend\n",
        "module Été\nend\n",
        "Été: Integer\n",
        "type été = Integer\n",
        "class Foo\n  def m: () -> Été\nend\n",
    ] {
        assert!(
            ruby_rbs::node::parse(src).is_err(),
            "rbs 4.2.0 rejects: {src}"
        );
    }
}

/// End to end through the project loader: the declarations of a file with
/// non-ASCII member names are indexed under their exact names.
#[test]
fn non_ascii_member_names_round_trip_through_the_index() {
    let dir = std::env::temp_dir().join(format!(
        "rigor_non_ascii_ident_sig_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("foo.rbs"),
        "class NonAsciiFoo\n  @été: Integer\n  def été: () -> Integer\n  def ñ!: () -> String\n  \
         def self.ç: () -> Integer\n  def plain: () -> Integer\nend\n",
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert!(idx.knows_class("NonAsciiFoo"));
    assert!(idx.class_has_method("NonAsciiFoo", "été"));
    assert!(idx.class_has_method("NonAsciiFoo", "ñ!"));
    assert!(idx.class_has_method("NonAsciiFoo", "plain"));
    assert!(idx.class_has_singleton_method("NonAsciiFoo", "ç"));
    assert_eq!(idx.method_return("NonAsciiFoo", "été"), Some("Integer"));
    assert!(idx.ivar_declared_type("NonAsciiFoo", "@été").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
