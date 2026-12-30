use super::*;
use rigor_parse::{lower, parse, Node};

/// The type of the LAST receiver-bearing call in `src`, rendered. Wired like
/// the analyze pass (source index + lexical scopes) so the shadow/lexical
/// gates the stage-2 arms consult are live.
fn ty_of_last_recv_call(src: &[u8]) -> String {
    let ast = lower(&parse(src));
    let index = CoreIndex::new();
    let source = SourceIndex::build(&ast, &index);
    let scopes = lexical_scopes(&ast);
    let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
    let mut i = Interner::new();
    let env = TypeEnv::new();
    let call_id = ast
        .iter()
        .filter_map(|(id, n)| matches!(n, Node::Call { receiver: Some(_), .. }).then_some(id))
        .last()
        .unwrap();
    let ty = typer.type_of(&ast, call_id, &env, &mut i);
    let name = index.class_name_of(&i, ty).map(str::to_string);
    name.unwrap_or_else(|| {
        rigor_types::describe_named(&i, ty, &|class| {
            index
                .class_name_for_id(class)
                .map(str::to_string)
                .or_else(|| source.class_name_for_id(class).map(str::to_string))
        })
    })
}

/// The user-facing type of the LAST receiver-bearing call. Unlike
/// [`ty_of_last_recv_call`], this does not collapse a refinement/difference
/// carrier to its erased dispatch class, so it can pin the refinement rows of
/// rigor-rs#907.
fn ty_display_of_last_recv_call(src: &[u8]) -> String {
    let ast = lower(&parse(src));
    let index = CoreIndex::new();
    let source = SourceIndex::build(&ast, &index);
    let scopes = lexical_scopes(&ast);
    let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
    let mut i = Interner::new();
    let env = TypeEnv::new();
    let call_id = ast
        .iter()
        .filter_map(|(id, n)| matches!(n, Node::Call { receiver: Some(_), .. }).then_some(id))
        .last()
        .unwrap();
    let ty = typer.type_of(&ast, call_id, &env, &mut i);
    let resolve = |class: rigor_types::ClassId| {
        index
            .class_name_for_id(class)
            .map(str::to_string)
            .or_else(|| source.class_name_for_id(class).map(str::to_string))
    };
    rigor_types::describe_named(&i, ty, &resolve)
}

// --- 2a: `Dir.glob` / `Dir.[]` -----------------------------------------

/// FIRE (oracle c02): `Dir.glob(...)` types `Array` on the BLOCK-FREE call
/// path even though its block overload returns `nil`. `Dir[...]` (single
/// overload, oracle c01) is the untouched control that already worked.
#[test]
fn s2a_dir_glob_block_free_types_array() {
    assert_eq!(ty_of_last_recv_call(b"x = Dir.glob('*.rb')\n"), "Array");
    assert_eq!(ty_of_last_recv_call(b"x = Dir['*.rb']\n"), "Array");
}

/// DECLINE: a singleton whose overloads diverge for a reason OTHER than a
/// block (`Random.rand`: `Float` vs `Integer` …) is unchanged — the
/// block-free slot is empty for it, so the arm cannot invent a return.
/// A BLOCK-bearing `Dir.glob { }` also stays Dynamic (it routes to
/// `type_block_call`, which reads `block_returns`, not this slot).
#[test]
fn s2a_divergent_overloads_and_block_form_decline() {
    assert_eq!(ty_of_last_recv_call(b"m = Random.rand(2)\n"), "Dynamic[top]");
    assert_eq!(
        ty_of_last_recv_call(b"x = Dir.glob('*.rb') { |f| f }\n"),
        "Dynamic[top]"
    );
}

// --- 2b: `ENV` ----------------------------------------------------------

/// FIRE (oracle c03): `ENV` is declared `ENV: RBS::Unnamed::ENVClass` in
/// core RBS, so `ENV.keys` types `Array`.
#[test]
fn s2b_env_object_constant_types_its_declared_return() {
    assert_eq!(ty_of_last_recv_call(b"def f\n  x = ENV.keys\nend\n"), "Array");
    assert_eq!(ty_of_last_recv_call(b"def f\n  x = ENV.to_hash\nend\n"), "Hash");
}

/// DECLINE: a PROJECT `ENV` constant makes the core declaration the wrong
/// surface. Probed at the pin: with `ENV = Object.new` the reference reports
/// `undefined method 'keys' for Object` — a different diagnostic — so typing
/// the chain as `Array` here was an oracle FP. A project `module ENV`
/// declines through the same lexical shadow gate, and a method the declared
/// class does not define declines for lack of a return.
#[test]
fn s2b_project_env_shadow_declines() {
    assert_eq!(
        ty_of_last_recv_call(b"ENV = Object.new\ndef f\n  x = ENV.keys\nend\n"),
        "Dynamic[top]"
    );
    assert_eq!(
        ty_of_last_recv_call(b"module ENV\nend\ndef f\n  x = ENV.keys\nend\n"),
        "Dynamic[top]"
    );
    assert_eq!(
        ty_of_last_recv_call(b"def f\n  x = ENV.frobnicate_zzz\nend\n"),
        "Dynamic[top]"
    );
}

// --- 2c: block-free INSTANCE returns (`String#split`) -------------------

/// FIRE (oracle c08b): `String#split` declares `(…) { … } -> self` beside
/// `(…) -> Array[String]`; the block-free call site types `Array`.
#[test]
fn s2c_string_split_block_free_types_array() {
    assert_eq!(ty_of_last_recv_call(b"x = 'a:b'.split(':', 2)\n"), "Array");
}

/// DECLINE: the BLOCK form of the same method does not read the block-free
/// slot (`'a'.split(':') { }` types through `block_returns`, which records
/// the `self` return ⇒ String), and a method with no block overload is
/// unchanged.
#[test]
fn s2c_block_form_and_plain_methods_unchanged() {
    assert_eq!(ty_of_last_recv_call(b"x = 'a:b'.split(':') { |p| p }\n"), "String");
    assert_eq!(ty_of_last_recv_call(b"x = 'a'.upcase\n"), "String");
    assert_eq!(ty_of_last_recv_call(b"x = 'a'.frobnicate_zzz\n"), "Dynamic[top]");
}

// --- 907: call returns on typed constant receivers -----------------------

/// FIRE (oracle probes in #907): the RBS constant receivers carry their
/// declared type arguments into method dispatch, and ordinary RBS returns keep
/// their nilable/bool shape. Master types every one of these `Dynamic[top]`
/// except `ENV.values_at`, which it over-erases to bare `Array`.
#[test]
fn c907_constant_receiver_call_returns_type() {
    assert_eq!(ty_display_of_last_recv_call(b"x = ENV.fetch(\"X\")\n"), "String");
    assert_eq!(
        ty_display_of_last_recv_call(b"x = ENV.values_at(\"X\")\n"),
        "Array[String?]"
    );
    assert_eq!(ty_display_of_last_recv_call(b"x = ARGV.first\n"), "String");
    assert_eq!(ty_display_of_last_recv_call(b"x = Float::NAN.nan?\n"), "bool");
}

#[test]
fn c907_constant_receiver_declines_non_plain_fetch_calls() {
    // An empty block still selects fetch's block overload in the oracle.
    // Do not substitute the one-argument non-block overload's String.
    for src in [
        b"x = ENV.fetch('X') {}\n".as_slice(),
        b"x = ENV.fetch('X', 2)\n".as_slice(),
        b"x = ENV.fetch(*['X'])\n".as_slice(),
    ] {
        assert_eq!(ty_display_of_last_recv_call(src), "Dynamic[top]");
    }
}

/// FIRE (oracle probe in #907): `Array#first`'s
/// `%a{implicitly-returns-nil}` answer types `String` for dispatch but does
/// not prove a conditional away. The non-annotated `ENV.fetch` control keeps
/// the proof-shaped nominal and elides the nil arm exactly as the reference
/// does.
#[test]
fn c907_implicitly_returns_nil_is_not_branch_proof() {
    let binding_type = |src: &[u8]| {
        let ast = lower(&parse(src));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut i = Interner::new();
        let env = typer.build_toplevel_env(&ast, &mut i);
        let ty = *env.get("h").expect("h bound");
        let resolve = |class: rigor_types::ClassId| {
            index
                .class_name_for_id(class)
                .map(str::to_string)
                .or_else(|| source.class_name_for_id(class).map(str::to_string))
        };
        rigor_types::describe_named(&i, ty, &resolve)
    };
    assert_eq!(
        binding_type(b"c = ARGV.first\nh = c ? \"s\" : nil\n"),
        "\"s\"?"
    );
    assert_eq!(
        binding_type(b"c = ENV.fetch(\"X\")\nh = c ? \"s\" : nil\n"),
        "\"s\""
    );
}

/// rigor-rs#1485 — `Array#[]`'s `%a{implicitly-returns-nil}` answer is an
/// optimistic carrier, so it must not elide the ternary arm: the reference
/// keeps `[1] | [2]` for both the direct predicate and a local carrying the
/// mark.
#[test]
fn issue_1485_array_index_optimistic_return_keeps_branch_union() {
    let binding_type = |src: &[u8]| {
        let ast = lower(&parse(src));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let scopes = lexical_scopes(&ast);
        let typer = Typer::with_source(&index, &source).with_lexical_scopes(&scopes);
        let mut i = Interner::new();
        let env = typer.build_toplevel_env(&ast, &mut i);
        let ty = *env.get("y").expect("y bound");
        let resolve = |class: rigor_types::ClassId| {
            index
                .class_name_for_id(class)
                .map(str::to_string)
                .or_else(|| source.class_name_for_id(class).map(str::to_string))
        };
        rigor_types::describe_named(&i, ty, &resolve)
    };
    assert_eq!(binding_type(b"y = ARGV[0] ? [1] : [2]\n"), "[1] | [2]");
    assert_eq!(
        binding_type(b"c = ARGV[0]\ny = c ? [1] : [2]\n"),
        "[1] | [2]"
    );
}

/// FIRE (oracle probe in #907): `non-empty-string` survives the case
/// transforms ShapeDispatch knows. Master erases the `RUBY_VERSION` carrier
/// to plain `String` across the call return.
#[test]
fn c907_refinement_survives_string_call_return() {
    assert_eq!(
        ty_display_of_last_recv_call(b"x = RUBY_VERSION.upcase\n"),
        "non-empty-string"
    );
    assert_eq!(
        ty_display_of_last_recv_call(b"x = RUBY_VERSION.downcase\n"),
        "non-empty-string"
    );
}

// --- 2e: `::`-qualified constant paths ----------------------------------

/// FIRE (oracle u1): the SAME C5 literal constant reached by a fully
/// qualified path types identically to the lexical read — the reference
/// resolves all three spellings to `[:high, :low]`.
const U1: &[u8] = b"module A\n  module B\n    class C\n      PR = { high: 1, low: 2 }.freeze\n\n      def lexical\n        x = PR.keys\n      end\n\n      def qualified\n        x = ::A::B::C::PR.keys\n      end\n    end\n  end\nend\n";

#[test]
fn s2e_qualified_constant_path_resolves() {
    // The last receiver-bearing call is the qualified spelling's `.keys`.
    assert_eq!(ty_of_last_recv_call(U1), "Array");
}

/// K5: `B::C::PR` inside `module A` walks `Module.nesting` innermost first,
/// so `A::B::C::PR` wins over the top-level `B::C::PR` (oracle v0.4.8:
/// `[:nested]`). An unknown path still declines.
#[test]
fn s2e_ambiguous_qualified_path_declines() {
    let src = b"module B\n  module C\n    PR = { top: 1 }.freeze\n  end\nend\n\nmodule A\n  module B\n    module C\n      PR = { nested: 1 }.freeze\n    end\n  end\n\n  class Use\n    def f\n      x = B::C::PR.keys\n    end\n  end\nend\n";
    assert_eq!(ty_of_last_recv_call(src), "Array");
    assert_eq!(
        ty_of_last_recv_call(b"def f\n  x = ::No::Such::CONST_ZZZ.keys\nend\n"),
        "Dynamic[top]"
    );
}

/// K5: a fully-qualified path is the as-written candidate the top-level
/// rung (and the segment walk) consults. Same-file `G::Client::Blob::ATTRS`
/// read from sibling `Stitcher` folds on oracle v0.4.8 (`{ a: 1 }`). The
/// gitlab sweep row that must stay silent is a different shape (relative
/// `DiffBlob::ATTRS` plus per-file / mutation gates), not this spelling.
#[test]
fn s2e_cross_namespace_path_declines() {
    let src = b"module G\n  module Client\n    class Blob\n      ATTRS = { a: 1 }.freeze\n    end\n\n    class Stitcher\n      def f\n        x = G::Client::Blob::ATTRS.keys\n      end\n    end\n  end\nend\n";
    assert_eq!(ty_of_last_recv_call(src), "Array");
}

/// FIRE (rigor-rs#907): a NILABLE declared return on the object constant's
/// class keeps its union. `ENVClass#[]` is `(String) -> String?`; the
/// reference carries `String | nil`. That union still declines direct
/// undefined-method dispatch, while a non-nil projection such as `.strip`
/// can type through the non-nil fragment — unlike the old bare-`String`
/// answer, which both drifted and over-fired. `ENV.keys` (non-nilable) is
/// the positive control in `s2b_env_object_constant_types_its_declared_return`.
#[test]
fn s2b_nilable_object_constant_return_types_union() {
    assert_eq!(
        ty_display_of_last_recv_call(b"def f\n  x = ENV['HOME']\nend\n"),
        "String?"
    );
}

// --- 878: `constant_for_name` (RBS constant decls + refinements) ---------

/// FIRE (oracle probes): a bare non-class constant read types through the
/// `constant_for_name` rung — tier-2 runtime-String refinement
/// (`RUBY_VERSION` → `non-empty-string`, so `.upcase` is `String`) and
/// RBS `constant_type` (`ARGV` → `Array[String]`, `Float::DIG` →
/// `Integer`, `ENV` → `RBS::Unnamed::ENVClass`). Tier-1
/// `FOLDED_CONSTANTS` mints a `Constant(Float)` (`Math::PI` → `3.14…`),
/// which call dispatch does not yet carry a method answer for — a
/// pre-existing folded-constant gap, not this rung's.
#[test]
fn c878_refinement_and_rbs_constants_type() {
    assert_eq!(
        ty_of_last_recv_call(b"def f\n  x = ARGV.length\nend\n"),
        "Integer"
    );
    assert_eq!(
        ty_of_last_recv_call(b"def f\n  x = RUBY_VERSION.upcase\nend\n"),
        "String"
    );
    assert_eq!(
        ty_of_last_recv_call(b"def f\n  x = Float::DIG.to_s\nend\n"),
        "String"
    );
}

/// FIRE (oracle probe): the lexical ladder reaches the toplevel candidate
/// — `ARGV` read inside `module M` still types `Array[String]` because the
/// `M::ARGV` candidate is unbound and the walk continues to `ARGV`.
#[test]
fn c878_lexical_ladder_reaches_toplevel() {
    assert_eq!(
        ty_of_last_recv_call(b"module M\n  def f\n    x = ARGV.length\n  end\nend\n"),
        "Integer"
    );
}

/// DECLINE (oracle probes): a project binding at ANY candidate ends the
/// walk — `module M; module ARGV` binds the `M::ARGV` candidate so the
/// read inside `M` stays Dynamic (the oracle is silent there), while a
/// TOPLEVEL `ARGV` read is untouched (the oracle still fires
/// `Array[String]` — `M::ARGV` is not its candidate).
#[test]
fn c878_project_decl_binds_only_its_candidate() {
    assert_eq!(
        ty_of_last_recv_call(
            b"module M\n  module ARGV\n  end\n  def f\n    x = ARGV.length\n  end\nend\n"
        ),
        "Dynamic[top]"
    );
    assert_eq!(
        ty_of_last_recv_call(
            b"module M\n  module ARGV\n  end\nend\ndef f\n  x = ARGV.length\nend\n"
        ),
        "Integer"
    );
}

/// DECLINE (oracle probes): a toplevel `class`/`module`/`=` binding of the
/// constant's own name ends the walk — `module ENV`, `class RUBY_VERSION`
/// and `ARGV = compute` all keep their reads Dynamic where the oracle is
/// silent (or answers via its in-source rungs, unported).
#[test]
fn c878_toplevel_project_binding_declines() {
    assert_eq!(
        ty_of_last_recv_call(b"module ENV\nend\ndef f\n  x = ENV.keys\nend\n"),
        "Dynamic[top]"
    );
    assert_eq!(
        ty_of_last_recv_call(b"class RUBY_VERSION\nend\ndef f\n  x = RUBY_VERSION.upcase\nend\n"),
        "Dynamic[top]"
    );
    assert_eq!(
        ty_of_last_recv_call(b"ARGV = compute\ndef f\n  x = ARGV.length\nend\n"),
        "Dynamic[top]"
    );
}

/// DECLINE (rigor-rs#878 review, oracle probes): `Module.nesting` entries are
/// AS-WRITTEN — `class Float::Sub` contributes ONE entry `Float::Sub`, so
/// `DIG` inside it is `Float::Sub::DIG`, then `DIG` — never `Float::DIG`
/// (the oracle is silent; splitting the entries fired `for Integer`).
#[test]
fn c878_review_compact_nesting_is_one_entry() {
    assert_eq!(
        ty_of_last_recv_call(b"class Float::Sub\n  def f\n    x = DIG + 1\n  end\nend\n"),
        "Dynamic[top]"
    );
    // Must-still-fire: nested `module Float; class Sub` DOES reach
    // `Float::DIG` (the oracle fires `for Integer`).
    assert_eq!(
        ty_of_last_recv_call(
            b"module Float\n  class Sub\n    def f\n      x = DIG + 1\n    end\n  end\nend\n"
        ),
        "Integer"
    );
}

/// DECLINE (rigor-rs#878 review, oracle probe): the ancestor rung sits
/// BETWEEN the nesting walk and the top level — a `Base::ARGV` write
/// binds `ARGV` inside `class Sub < Base` before the toplevel `ARGV`
/// rung (the oracle is silent; skipping the rung read `Array[String]`).
#[test]
fn c878_review_ancestor_binding_ends_the_walk() {
    assert_eq!(
        ty_of_last_recv_call(
            b"class Base\n  ARGV = $x\nend\nclass Sub < Base\n  def f\n    x = ARGV.length\n  end\nend\n"
        ),
        "Dynamic[top]"
    );
}

/// FIRE (rigor-rs#878 review, oracle probes): the ancestor rung ANSWERS
/// too — a same-file literal `Base::K = 5` folds `for 5` inside
/// `class Sub < Base` (the reference's in-source constants table), and a
/// `Float` namespace the project itself discovers (`class Float::Sub`)
/// makes `Sub < Float` consult `Float::DIG`.
#[test]
fn c878_review_ancestor_rung_answers() {
    assert_eq!(
        ty_of_last_recv_call(
            b"class Base\n  K = 5\nend\nclass Sub < Base\n  def f\n    x = K + 1\n  end\nend\n"
        ),
        "Integer"
    );
    assert_eq!(
        ty_of_last_recv_call(
            b"class Float::Sub\nend\nclass Sub < Float\n  def f\n    x = DIG + 1\n  end\nend\n"
        ),
        "Integer"
    );
    // Without the project `Float` discovery, `Sub < Float` consults nothing
    // (external superclass edge — the oracle is silent).
    assert_eq!(
        ty_of_last_recv_call(b"class Sub < Float\n  def f\n    x = DIG + 1\n  end\nend\n"),
        "Dynamic[top]"
    );
}

/// DECLINE (rigor-rs#878 review, oracle probe): `BigDecimal::ROUND_MODE`'s
/// declared type lives in the host-installed gem's `sig/` (an alias the
/// reference declines), not the vendored `Integer` — silent on both.
#[test]
fn c878_review_host_gem_sig_declines() {
    assert_eq!(
        ty_of_last_recv_call(b"def f\n  x = BigDecimal::ROUND_MODE + 1\nend\n"),
        "Dynamic[top]"
    );
}
