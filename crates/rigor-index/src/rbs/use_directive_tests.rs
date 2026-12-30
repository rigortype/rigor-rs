use super::*;

/// Issue #168: the `use` directives, `# resolve-type-names:` magic comment
/// and missing-referenced-type stubs a project `sig/` exercises, probed
/// through `receiver_method_return` / `is_synthesized_stub` — the surfaces
/// `call_dispatch` consults. Each test writes the .rbs fixtures its rows
/// need into its own temp dir (parallel `cargo test` shares none).
fn proj_dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rigor_use_dir_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, content) in files {
        std::fs::write(dir.join(file), content).unwrap();
    }
    dir
}

/// `use Foo::*` wildcard, `use X as Y` alias, and `use X` (same-name) all map
/// member-level references the way `UseMap::build_map` leaves them; an
/// interface alias lands on an interface (unqualified ⇒ the return lookup
/// declines to `Dynamic`, matching `Dynamic[top]`).
#[test]
fn use_directives_resolve_member_returns() {
    let dir = proj_dir(
        "alias_wildcard",
        &[
            (
                "foo.rbs",
                "module Foo\n  class Impl\n    def make: () -> Integer\n  end\n  interface _Bar\n    def bar: () -> String\n  end\nend\n",
            ),
            (
                "consumer.rbs",
                "use Foo::*\nuse Foo::Impl as AliasImpl\nuse Foo::_Bar as _Baz\n\nclass Consumer\n  def use_it: () -> Impl\n  def aliased: () -> AliasImpl\n  def aliased_i: () -> _Baz\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert_eq!(
        idx.receiver_method_return("Consumer", "use_it"),
        Some(("Foo::Impl", false))
    );
    assert_eq!(
        idx.receiver_method_return("Consumer", "aliased"),
        Some(("Foo::Impl", false))
    );
    // `_Baz` ⇒ `Foo::_Bar` is an INTERFACE — never a `qualified` key — so the
    // return lookup declines (the reference reads an interface receiver as
    // `Dynamic[top]` anyway).
    assert_eq!(idx.receiver_method_return("Consumer", "aliased_i"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A wildcard import's local names shadow a root decl of the same spelling
/// (`use Ns::*` maps `Impl` ⇒ `Ns::Impl`, beating `::Impl`).
#[test]
fn use_wildcard_shadows_root_name() {
    let dir = proj_dir(
        "wildcard_shadow",
        &[
            ("roots.rbs", "class Impl\nend\n"),
            ("resolved.rbs", "module Ns\n  class Impl\n  end\nend\n"),
            (
                "use_ns.rbs",
                "use Ns::*\n\nclass WildConsumer\n  def w: () -> Impl\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert_eq!(
        idx.receiver_method_return("WildConsumer", "w"),
        Some(("Ns::Impl", false))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// RBS lexical resolution binds the nearest scope FIRST: `Impl` written
/// inside `module Ns` means `Ns::Impl`, even though a root `Impl` exists.
/// `# resolve-type-names: false` stands that resolution down — the written
/// name stays root-only. `resolve_leaf_unique`'s uniqueness requirement
/// would decline BOTH (a deterministic answer lost); the project path
/// resolves them.
#[test]
fn lexical_shadowing_and_resolve_type_names_directive() {
    let dir = proj_dir(
        "lexical",
        &[
            ("roots.rbs", "class Impl\nend\n"),
            (
                "resolved.rbs",
                "module Ns\n  class Impl\n  end\n  class Uses1\n    def m: () -> Impl\n  end\nend\n",
            ),
            (
                "noresolve.rbs",
                "# resolve-type-names: false\nmodule Ns\n  class Uses2\n    def m: () -> Impl\n  end\nend\n",
            ),
            (
                "noconsumers.rbs",
                "module Other\n  class Uses3\n    def m: () -> Impl\n  end\nend\n",
            ),
            (
                "rt_true.rbs",
                "# resolve-type-names: true\nmodule Ns\n  class Uses4\n    def m: () -> Impl\n  end\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // Innermost-first: `Ns::Impl` shadows `::Impl` for `Ns::Uses1#m`.
    assert_eq!(
        idx.receiver_method_return("Ns::Uses1", "m"),
        Some(("Ns::Impl", false))
    );
    // The magic comment leaves the name root-only: `::Impl`, never `Ns::Impl`.
    assert_eq!(
        idx.receiver_method_return("Ns::Uses2", "m"),
        Some(("Impl", false))
    );
    // A lexical miss falls through to root (`Other::Impl` absent).
    assert_eq!(
        idx.receiver_method_return("Other::Uses3", "m"),
        Some(("Impl", false))
    );
    // `true` resolves exactly like a file with no directive.
    assert_eq!(
        idx.receiver_method_return("Ns::Uses4", "m"),
        Some(("Ns::Impl", false))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `stub_missing_referenced_types`: a method type naming an undeclared
/// `MissingClass` synthesizes an empty class (a `Dynamic[top]` receiver in
/// the reference — `is_synthesized_stub` gates it), an undeclared `_Missing`
/// synthesizes an interface (which never joins the class/module stub set),
/// and a `use`-mapped missing name stubs at the RESOLVED spelling.
#[test]
fn missing_referenced_types_are_stubbed() {
    let dir = proj_dir(
        "stubs",
        &[
            ("foo.rbs", "module Foo\n  class Impl\n  end\nend\n"),
            (
                "consumer.rbs",
                "class Consumer\n  def missing_i: () -> _Missing\n  def missing_c: () -> MissingClass\n  def take: (_Missing2 x) -> Integer\nend\n",
            ),
            (
                "alias_miss.rbs",
                "use Foo::Nope\n\nclass AliasMiss\n  def n: () -> Nope\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // The class stub joins `synthesized_type_names`; the return still names
    // it (dispatch maps it to `Dynamic[top]` through `is_synthesized_stub`).
    assert_eq!(
        idx.receiver_method_return("Consumer", "missing_c"),
        Some(("MissingClass", false))
    );
    assert!(idx.is_synthesized_stub("MissingClass"));
    // The interface stub does NOT join the class/module set — but the name
    // was still recognized (a param-position reference stubbed too: the file
    // loads and `take` keeps its `Integer` return).
    assert!(!idx.is_synthesized_stub("_Missing"));
    assert_eq!(
        idx.receiver_method_return("Consumer", "missing_i"),
        None
    );
    assert_eq!(
        idx.receiver_method_return("Consumer", "take"),
        Some(("Integer", false))
    );
    // `use Foo::Nope` ⇒ `Nope` resolves to `Foo::Nope`, which is what gets
    // stubbed — not a root `Nope`.
    assert_eq!(
        idx.receiver_method_return("AliasMiss", "n"),
        Some(("Foo::Nope", false))
    );
    assert!(idx.is_synthesized_stub("Foo::Nope"));
    assert!(!idx.is_synthesized_stub("Nope"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Review finding: a nearer lexical scope binding `scope::head` as a
/// class/module ALIAS (or interface/type alias) wins in RBS
/// (`resolve_head_namespace` checks `aliased_name?`/`has_type_name?`), and
/// the reference then follows the alias target — unmodelled here. The port
/// must DECLINE, not skip to a same-named outer/root class: with `Ns::Alias
/// = Other` and a root `Alias::Bar`, `-> Alias::Bar` written inside `Ns`
/// means `Other::Bar` to the reference, so binding the root `Alias::Bar`
/// would type calls by the wrong class (an FP vector).
#[test]
fn lexical_alias_head_declines_rather_than_bind_wrong_namesake() {
    let dir = proj_dir(
        "alias_head",
        &[(
            "alias.rbs",
            "module Ns\n  class Alias = Other\n  class User\n    def m: () -> Alias::Bar\n    def bare: () -> Alias\n  end\nend\nmodule Other\n  class Bar\n    def real: () -> Integer\n  end\nend\nmodule Alias\n  class Bar\n    def wrong: () -> String\n  end\nend\n",
        )],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // Declines — never `Some("Alias::Bar")` (the wrong root namesake).
    assert_eq!(idx.receiver_method_return("Ns::User", "m"), None);
    assert_eq!(idx.receiver_method_return("Ns::User", "bare"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The tuple twin resolves element names through the same project path
/// (`[Integer, Impl]` inside `module Foo` ⇒ `Foo::Impl`), and
/// `project_sig_chain_ok` reports an unbuildable superclass chain the way
/// the reference's `build_instance` failure reads.
#[test]
fn tuple_elements_and_unbuildable_chain() {
    let dir = proj_dir(
        "tuple_chain",
        &[
            (
                "foo.rbs",
                "module Foo\n  class Impl\n    def pair: () -> [Integer, Impl]\n  end\nend\n",
            ),
            (
                "sub.rbs",
                "class Sub < MissingBase\n  def real: () -> Integer\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert_eq!(
        idx.receiver_method_tuple_return("Foo::Impl", "pair"),
        Some(vec![
            RbsReturnShape::Class("Integer"),
            RbsReturnShape::Class("Foo::Impl"),
        ])
    );
    assert!(idx.project_sig_chain_ok("Foo::Impl"));
    assert!(!idx.project_sig_chain_ok("Sub"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A module self-type's written name must resolve through the reference's
/// head-first walk, not a second whole-name lookup: `Ns::Alias` is a class
/// alias, so `Alias::Bar` under `module Ns` binds the alias head and
/// normalizes through an `old_name` target the port never records — the
/// chain declines even though a root `Alias::Bar` namesake exists (the
/// reference keeps the unresolvable name relative and `absolute!` roots
/// it, but the bound-alias outcome is unmodelled, and a type-alias leaf
/// self-type fails `build_instance` the same way). Controls: a declared
/// interface self-type builds; a missing one does not.
#[test]
fn self_type_alias_head_declines_rather_than_bind_namesake() {
    let dir = proj_dir(
        "self_type_alias",
        &[(
            "m.rbs",
            "module Ns\n  class Alias = Other\n  module M : Alias::Bar\n    def f: () -> Integer\n  end\nend\nmodule Alias\n  class Bar\n  end\nend\ninterface _I\nend\nmodule Via : _I\nend\nmodule Gone : _Missing\nend\n",
        )],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // Bound-alias head ⇒ unmodelled ⇒ decline, never `Alias::Bar` at root.
    assert!(!idx.project_sig_chain_ok("Ns::M"));
    // `module Via : _I` — a declared interface self-type builds.
    assert!(idx.project_sig_chain_ok("Via"));
    // `_Missing` is only referenced as a self-type NAME, which the stub
    // pass deliberately does not synthesize — `build_interface` fails.
    assert!(!idx.project_sig_chain_ok("Gone"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Upstream #3837 `UnresolvableUseClauses.prepare`: a project file holding
/// `use Nope::*` whose namespace no declaration lives under is quarantined
/// whole (its names read `Dynamic`), while a resolvable wildcard control
/// still resolves.
#[test]
fn unresolvable_wildcard_use_quarantines_the_file() {
    let dir = proj_dir(
        "use_quarantine",
        &[
            (
                "nope.rbs",
                "use Nope::*\nclass Qd\n  def good: () -> Integer\nend\n",
            ),
            (
                "fine.rbs",
                "class Fine\n  def good: () -> String\nend\n",
            ),
            (
                "ok.rbs",
                "use Outer::*\nmodule Outer\n  class Inner\n    def i: () -> Integer\n  end\nend\n\
                 class Qe\n  def e: () -> Inner\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert!(!idx.knows_class("Qd"));
    assert_eq!(idx.receiver_method_return("Qd", "good"), None);
    assert_eq!(idx.receiver_method_return("Fine", "good"), Some(("String", false)));
    assert_eq!(
        idx.receiver_method_return("Qe", "e"),
        Some(("Outer::Inner", false))
    );
    let quarantined = idx.quarantined_signatures();
    assert_eq!(quarantined.len(), 1, "{quarantined:?}");
    assert!(quarantined[0].path.ends_with("nope.rbs"), "{quarantined:?}");
    assert!(
        quarantined[0].note.contains("use Nope::* names a namespace no declaration lives under"),
        "{quarantined:?}"
    );
    assert!(!idx.quarantine_incomplete());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The prepare fixpoint: quarantining `alpha.rbs` removes `Alpha`'s namespace,
/// so `user.rbs`'s `use Alpha::*` is orphaned and quarantined on the next
/// pass. A namespace another surviving file still declares keeps its reader
/// (`use Shared::*` stays resolvable through `Shared::Kept`).
#[test]
fn unresolvable_wildcard_use_cascades_to_orphaned_readers() {
    let dir = proj_dir(
        "use_orphan",
        &[
            (
                "alpha.rbs",
                "use Nope::*\nmodule Alpha\n  class X\n    def good: () -> Integer\n  end\nend\n",
            ),
            (
                "user.rbs",
                "use Alpha::*\nclass User\n  def x: () -> X\nend\n",
            ),
            (
                "shared_a.rbs",
                "use Nope::*\nmodule Shared\n  class Dropped\n  end\nend\n",
            ),
            (
                "shared_b.rbs",
                "module Shared\n  class Kept\n    def k: () -> Integer\n  end\nend\n",
            ),
            (
                "reader.rbs",
                "use Shared::*\nclass Reader\n  def k: () -> Kept\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert!(!idx.knows_class("Alpha::X"));
    assert!(!idx.knows_class("User"));
    assert_eq!(
        idx.receiver_method_return("Reader", "k"),
        Some(("Shared::Kept", false))
    );
    let paths: Vec<String> = idx
        .quarantined_signatures()
        .iter()
        .map(|entry| entry.path.rsplit('/').next().unwrap_or(entry.path).to_string())
        .collect();
    assert_eq!(
        paths,
        vec![
            "alpha.rbs".to_string(),
            "shared_a.rbs".to_string(),
            "user.rbs".to_string()
        ],
        "{:?}",
        idx.quarantined_signatures()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The reference's `quarantined_signatures` order: parse-quarantined files
/// (sorted) first, then collision/`use`-quarantined files (sorted).
#[test]
fn quarantined_list_puts_parse_failures_before_collision_and_use() {
    let dir = proj_dir(
        "use_order",
        &[
            ("z_broken.rbs", "class Broken\n  def x: () ->\n"),
            (
                "a_nope.rbs",
                "use Nope::*\nclass Qd\n  def good: () -> Integer\nend\n",
            ),
            (
                "m_collide.rbs",
                "module String\n  def extra: () -> Integer\nend\n",
            ),
        ],
    );
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    let names: Vec<String> = idx
        .quarantined_signatures()
        .iter()
        .map(|entry| entry.path.rsplit('/').next().unwrap_or(entry.path).to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "z_broken.rbs".to_string(),
            "a_nope.rbs".to_string(),
            "m_collide.rbs".to_string()
        ],
        "{:?}",
        idx.quarantined_signatures()
    );
    assert!(!idx.quarantine_incomplete());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A signature file the port cannot read as UTF-8 is one it cannot prove the
/// reference's quarantine list for — the run-level row declines.
#[test]
fn unreadable_signature_marks_quarantine_incomplete() {
    let dir = proj_dir(
        "use_unreadable",
        &[("broken.rbs", "class Broken\n  def x: () ->\n")],
    );
    std::fs::write(dir.join("bad_utf8.rbs"), [0xff, 0xfe, 0x00]).unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    assert!(idx.quarantine_incomplete());
    let _ = std::fs::remove_dir_all(&dir);
}
