use super::*;
use rigor_parse::{lower, parse, LoweredAst};
use rigor_types::Interner;
use rigor_index::CoreIndex;

fn lower_src(src: &[u8]) -> LoweredAst {
    lower(&parse(src))
}

/// Build a PROJECT index over one source string.
fn build_one(src: &[u8], core: &CoreIndex) -> (LoweredAst, SourceIndex) {
    let ast = lower_src(src);
    let idx = SourceIndex::build(&ast, core);
    (ast, idx)
}

// --- tier-4b positive: tail types to a concrete core class ---------------

#[test]
fn infers_interpolation_return_as_string() {
    // `def full_name; "#{first} #{last}"; end` — the tail is an interpolated
    // String, which always types String ⇒ ("User","full_name") -> "String".
    let core = CoreIndex::new();
    let (_ast, idx) = build_one(
        b"class User\n  def full_name\n    \"#{first} #{last}\"\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.method_return("User", "full_name"), Some("String"));
}

#[test]
fn infers_integer_and_array_literal_returns() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def n\n    42\n  end\n  def a\n    [1, 2]\n  end\nend\n", &core);
    assert_eq!(idx.method_return("C", "n"), Some("Integer"));
    assert_eq!(idx.method_return("C", "a"), Some("Array"));
}

#[test]
fn infers_core_call_tail_return() {
    // `def shout; "x".upcase; end` — `"x".upcase` folds to a String constant,
    // whose class is String ⇒ "String".
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def shout\n    \"x\".upcase\n  end\nend\n", &core);
    assert_eq!(idx.method_return("C", "shout"), Some("String"));
}

#[test]
fn infers_cross_file_return() {
    // A class defined in ast[0] is inferred even though it is `.new`'d in
    // ast[1]; the return map is keyed by NAME, so it is cross-file safe.
    let core = CoreIndex::new();
    let a0 = lower_src(b"class User\n  def full_name\n    \"#{a} #{b}\"\n  end\nend\n");
    let a1 = lower_src(b"u = User.new\nu.full_name.lenght\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert_eq!(idx.method_return("User", "full_name"), Some("String"));
}

// --- tier-4b negative: no entry under the gates --------------------------

#[test]
fn param_dependent_body_declines() {
    // `def n(x); x; end` — `x` is an unbound param ⇒ Dynamic ⇒ no entry.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def n(x)\n    x\n  end\nend\n", &core);
    assert_eq!(idx.method_return("C", "n"), None);
}

#[test]
fn ivar_body_declines() {
    // `def name; @name; end` — an ivar read types Dynamic ⇒ no entry.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def name\n    @name\n  end\nend\n", &core);
    assert_eq!(idx.method_return("C", "name"), None);
}

#[test]
fn explicit_return_declines() {
    // Any explicit `return` ⇒ decline even if the tail would type.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class C\n  def m\n    return \"e\" if x\n    \"ok\"\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.method_return("C", "m"), None);
}

#[test]
fn conditional_tail_declines() {
    // The tail is an `if` expression (branch carrier) ⇒ decline.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class C\n  def m\n    if x\n      \"a\"\n    else\n      \"b\"\n    end\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.method_return("C", "m"), None);
}

#[test]
fn in_source_method_call_tail_declines() {
    // `def wrapper; other; end` calling another in-source (implicit-self)
    // method ⇒ Dynamic under the empty env ⇒ decline.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class C\n  def other\n    \"x\"\n  end\n  def wrapper\n    other\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.method_return("C", "wrapper"), None);
}

#[test]
fn disagreeing_reopened_defs_decline() {
    // `class C; def m; "s"; end; end` reopened with `def m; 1; end` —
    // String vs Integer disagree ⇒ the entry is removed (decline).
    let core = CoreIndex::new();
    let a0 = lower_src(b"class C\n  def m\n    \"s\"\n  end\nend\n");
    let a1 = lower_src(b"class C\n  def m\n    1\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert_eq!(idx.method_return("C", "m"), None);
}

#[test]
fn agreeing_reopened_defs_keep() {
    // Same return twice ⇒ keep.
    let core = CoreIndex::new();
    let a0 = lower_src(b"class C\n  def m\n    \"s\"\n  end\nend\n");
    let a1 = lower_src(b"class C\n  def m\n    \"t\"\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert_eq!(idx.method_return("C", "m"), Some("String"));
}

// --- tier-4b call-site PARAMETER BINDING descriptors ---------------------

#[test]
fn passthrough_param_records_bound_return() {
    // `def full(x); x; end` — the tail is a bare read of positional param 0,
    // so it records a param-bound descriptor (index 0, empty chain) and NO
    // param-independent return (the param is Dynamic under the empty env).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def full(x)\n    x\n  end\nend\n", &core);
    assert_eq!(idx.method_return("C", "full"), None);
    assert_eq!(
        idx.param_bound_return("C", "full"),
        Some(&ParamBoundReturn { param_index: 0, chain: vec![] })
    );
}

#[test]
fn second_param_records_correct_index() {
    // `def pick(a, b); b; end` — the tail reads the SECOND positional param,
    // so the descriptor binds index 1.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def pick(a, b)\n    b\n  end\nend\n", &core);
    assert_eq!(
        idx.param_bound_return("C", "pick"),
        Some(&ParamBoundReturn { param_index: 1, chain: vec![] })
    );
}

#[test]
fn core_transform_param_records_chain() {
    // `def up(x); x.upcase.strip; end` — a no-arg core chain rooted at param
    // 0 records `{ index: 0, chain: ["upcase", "strip"] }` (apply order).
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"class C\n  def up(x)\n    x.upcase.strip\n  end\nend\n", &core);
    assert_eq!(
        idx.param_bound_return("C", "up"),
        Some(&ParamBoundReturn {
            param_index: 0,
            chain: vec!["upcase".into(), "strip".into()]
        })
    );
}

#[test]
fn splat_param_declines_binding() {
    // `def f(*xs); xs; end` — a splat breaks the positional index map ⇒ no
    // param-bound entry (and `xs` is param-rooted, so no independent entry).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def f(*xs)\n    xs\n  end\nend\n", &core);
    assert_eq!(idx.param_bound_return("C", "f"), None);
    assert_eq!(idx.method_return("C", "f"), None);
}

#[test]
fn kwarg_param_declines_binding() {
    // `def f(x, k:); x; end` — a keyword param ⇒ decline (params == None).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def f(x, k:)\n    x\n  end\nend\n", &core);
    assert_eq!(idx.param_bound_return("C", "f"), None);
}

#[test]
fn default_param_declines_binding() {
    // `def f(x = 1); x; end` — an optional (defaulted) param ⇒ decline.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def f(x = 1)\n    x\n  end\nend\n", &core);
    assert_eq!(idx.param_bound_return("C", "f"), None);
}

#[test]
fn block_param_declines_binding() {
    // `def f(x, &blk); x; end` — a block param ⇒ decline.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class C\n  def f(x, &blk)\n    x\n  end\nend\n", &core);
    assert_eq!(idx.param_bound_return("C", "f"), None);
}

#[test]
fn chain_with_args_declines_binding() {
    // `def f(x); x.fetch(0); end` — a chain step that carries an argument is
    // not a no-arg core call ⇒ decline (we bind only the root param).
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"class C\n  def f(x)\n    x.fetch(0)\n  end\nend\n", &core);
    assert_eq!(idx.param_bound_return("C", "f"), None);
}

#[test]
fn non_param_root_tail_declines_binding() {
    // `def f(x); @y.upcase; end` — the chain root is an ivar, not a param ⇒
    // no param-bound entry.
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"class C\n  def f(x)\n    @y.upcase\n  end\nend\n", &core);
    assert_eq!(idx.param_bound_return("C", "f"), None);
}

#[test]
fn explicit_return_declines_param_binding() {
    // An explicit `return` ⇒ decline even for a param-rooted tail.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class C\n  def f(x)\n    return x if x\n    x\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.param_bound_return("C", "f"), None);
}

#[test]
fn disagreeing_reopened_param_bound_declines() {
    // `def m(x); x; end` reopened with `def m(a, b); b; end` — index 0 vs 1
    // disagree ⇒ the param-bound entry is removed.
    let core = CoreIndex::new();
    let a0 = lower_src(b"class C\n  def m(x)\n    x\n  end\nend\n");
    let a1 = lower_src(b"class C\n  def m(a, b)\n    b\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert_eq!(idx.param_bound_return("C", "m"), None);
}

// --- ADR-35 slice 1: override-visibility ancestor walk -------------------

#[test]
fn method_visibility_reads_own_table() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class C\n  def a\n  end\n  private\n  def b\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.method_visibility("C", "a"), Some(Visibility::Public));
    assert_eq!(idx.method_visibility("C", "b"), Some(Visibility::Private));
    assert_eq!(idx.method_visibility("C", "missing"), None);
}

#[test]
fn nearest_ancestor_walks_superclass() {
    // B < A; A defines `foo` (public). The nearest ancestor of B defining
    // `foo` is A with Public.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class A\n  def foo\n  end\nend\nclass B < A\n  private\n  def foo\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.nearest_ancestor_defining("B", "foo"),
        Some(("A".to_string(), Some(Visibility::Public)))
    );
}

#[test]
fn nearest_ancestor_prefers_included_module_over_superclass() {
    // B includes M and is < A; both define `foo`. MRO ⇒ the included module
    // M is the nearest ancestor.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M\n  def foo\n  end\nend\nclass A\n  def foo\n  end\nend\nclass B < A\n  include M\n  def bar\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.nearest_ancestor_defining("B", "foo"),
        Some(("M".to_string(), Some(Visibility::Public)))
    );
}

#[test]
fn nearest_ancestor_none_when_no_project_ancestor_defines() {
    // B < A but A does not define `foo` ⇒ no defining ancestor.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class A\n  def other\n  end\nend\nclass B < A\n  def foo\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.nearest_ancestor_defining("B", "foo"), None);
}

#[test]
fn nearest_ancestor_skips_rbs_third_party_super() {
    // `class B < ApplicationRecord` — the super is not a project source class
    // ⇒ dropped ⇒ no defining ancestor (RBS-ancestor carve-out).
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"class B < ApplicationRecord\n  private\n  def foo\n  end\nend\n", &core);
    assert_eq!(idx.nearest_ancestor_defining("B", "foo"), None);
}

#[test]
fn nearest_ancestor_returns_unknown_visibility_for_methods_only_entry() {
    // The keystone path: an ancestor that DEFINES the method (in `methods`)
    // but has NO visibility-table entry returns `(ancestor, None)` — the rule
    // layer must NOT synthesize Public from this. We construct a methods-only
    // entry directly (the public lowering keeps the two tables in lockstep, so
    // this exercises the data path that the "never synthesize Public" gate
    // guards against).
    let core = CoreIndex::new();
    let mut idx = SourceIndex::build(&lower_src(b"class B < A\n  def foo\n  end\nend\n"), &core);
    // Seed override class `A` with `foo` in `methods` only (no vis entry).
    idx.override_classes.insert(
        "A".to_string(),
        OverrideClass {
            superclass: None,
            includes: Vec::new(),
            extends: Vec::new(),
            method_visibilities: HashMap::new(),
            methods: ["foo".to_string()].into_iter().collect(),
            is_module: false,
            refines: Vec::new(),
            ..OverrideClass::default()
        },
    );
    assert_eq!(
        idx.nearest_ancestor_defining("B", "foo"),
        Some(("A".to_string(), None))
    );
}

#[test]
fn nearest_ancestor_does_not_merge_namespace_collisions() {
    // The gitlab-foss FP root cause: a controller includes `Groups::Params`
    // (which defines `group_params`, not `group`), while a DIFFERENT
    // `IssuableFinder::Params` defines a private `group`. With lexical
    // qualification the include resolves to `Groups::Params` ONLY, so `group`
    // has no project ancestor here ⇒ None (no phantom override).
    let core = CoreIndex::new();
    let groups_params = lower_src(
        b"module Groups\n  module Params\n    def group_params\n    end\n  end\nend\n",
    );
    let finder_params = lower_src(
        b"module IssuableFinder\n  module Params\n    private\n    def group\n    end\n  end\nend\n",
    );
    let controller = lower_src(
        b"module Organizations\n  class GroupsController\n    include Groups::Params\n    private\n    def group\n    end\n  end\nend\n",
    );
    let idx = SourceIndex::build_project(
        &[&groups_params, &finder_params, &controller],
        &core,
    );
    // The controller's `group` has NO project ancestor defining it (the
    // included `Groups::Params` lacks `group`; `IssuableFinder::Params` is not
    // an ancestor) ⇒ silent. This is the precise zero-FP guarantee.
    assert_eq!(
        idx.nearest_ancestor_defining("Organizations::GroupsController", "group"),
        None
    );
}

#[test]
fn nearest_ancestor_resolves_namespaced_include_path() {
    // `include Groups::Params` from a class in a different namespace resolves
    // to the fully-qualified `Groups::Params` (which DOES define the method).
    let core = CoreIndex::new();
    let m = lower_src(b"module Groups\n  module Params\n    def gp\n    end\n  end\nend\n");
    let c = lower_src(
        b"module Organizations\n  class Ctrl\n    include Groups::Params\n    private\n    def gp\n    end\n  end\nend\n",
    );
    let idx = SourceIndex::build_project(&[&m, &c], &core);
    assert_eq!(
        idx.nearest_ancestor_defining("Organizations::Ctrl", "gp"),
        Some(("Groups::Params".to_string(), Some(Visibility::Public)))
    );
}

#[test]
fn nearest_ancestor_cross_file_via_build_project() {
    // Parent A in file 0, subclass B in file 1 — the project build seeds both,
    // so the walk resolves A across files.
    let core = CoreIndex::new();
    let a0 = lower_src(b"class A\n  def foo\n  end\nend\n");
    let a1 = lower_src(b"class B < A\n  private\n  def foo\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert_eq!(
        idx.nearest_ancestor_defining("B", "foo"),
        Some(("A".to_string(), Some(Visibility::Public)))
    );
}

#[test]
fn nearest_ancestor_cycle_guarded() {
    // A < B and B < A (pathological cycle) — the walk terminates (None, no
    // panic/loop) when neither defines the method.
    let core = CoreIndex::new();
    let a0 = lower_src(b"class A < B\n  def x\n  end\nend\n");
    let a1 = lower_src(b"class B < A\n  def y\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert_eq!(idx.nearest_ancestor_defining("A", "foo"), None);
}

#[test]
fn class_name_for_id_of_recovers_source_name() {
    // A `Nominal` over a source-range id resolves to its class NAME (the
    // companion to the core `class_name_of`, which returns None for it).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class Point\n  def x\n    1\n  end\nend\n", &core);
    let mut i = Interner::new();
    let class = idx.class_id("Point").expect("Point registered");
    let ty = i.intern(rigor_types::Type::Nominal { class, args: vec![] });
    assert_eq!(idx.class_name_for_id_of(&i, ty), Some("Point"));
    // A Dynamic carrier ⇒ None.
    let u = i.untyped();
    assert_eq!(idx.class_name_for_id_of(&i, u), None);
}

// --- ADR-0038 interprocedural literal-tail fold ---------------------------

/// Build a PROJECT index over N source strings.
fn build_many(srcs: &[&[u8]], core: &CoreIndex) -> SourceIndex {
    let asts: Vec<LoweredAst> = srcs.iter().map(|s| lower_src(s)).collect();
    let refs: Vec<&LoweredAst> = asts.iter().collect();
    SourceIndex::build_project(&refs, core)
}

#[test]
fn const_singleton_bare_literal_folds() {
    // `module M; def self.ro?; false; end; end` ⇒ `M.ro?` folds to false.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"module M\n  def self.ro?\n    false\n  end\nend\n", &core);
    assert_eq!(idx.const_singleton_literal("M", "ro?"), Some(Scalar::Bool(false)));
}

#[test]
fn const_singleton_class_receiver_folds() {
    // A CLASS (not just a module) singleton call folds too.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class K\n  def self.on?\n    true\n  end\nend\n", &core);
    assert_eq!(idx.const_singleton_literal("K", "on?"), Some(Scalar::Bool(true)));
}

#[test]
fn qualified_const_receiver_folds_stripping_leading_colons() {
    // `module Gitlab; module Database; def self.read_only?; false` keys the
    // fold at the QUALIFIED owner `Gitlab::Database`, matched by the dotted
    // receiver (with or without a leading `::`).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Gitlab\n  module Database\n    def self.read_only?\n      false\n    end\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("Gitlab::Database", "read_only?"),
        Some(Scalar::Bool(false))
    );
    assert_eq!(
        idx.const_singleton_literal("::Gitlab::Database", "read_only?"),
        Some(Scalar::Bool(false))
    );
}

#[test]
fn depth_two_bang_of_singleton_call_folds() {
    // `read_write? = !read_only?` — the tail `!read_only?` resolves the
    // OWN-CLASS singleton `read_only?` (false) and inverts it ⇒ true.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Gitlab\n  module Database\n    def self.read_only?\n      false\n    end\n    def self.read_write?\n      !read_only?\n    end\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("Gitlab::Database", "read_write?"),
        Some(Scalar::Bool(true))
    );
}

#[test]
fn toplevel_def_literal_ignores_the_pre_eval_registry() {
    // rigor-rs#491 review F2 — the reference folds a toplevel
    // `def f7(x) = 42` at a bare `f7(1)` even while a `pre_eval:` patch
    // binds the name on `Kernel` (or `Object`; probed on both engines:
    // `q.zz9` fires `for 42`), so the fold must keep its scalar with the
    // registry installed — the toplevel def path never consults it.
    let core = CoreIndex::new();
    let (_a, mut idx) = build_one(b"def f7(x) = 42\n", &core);
    idx.set_pre_eval_patches(Some(std::sync::Arc::new(PreEvalPatches::build(vec![
        rigor_parse::pre_eval::scan_pre_eval(b"module Kernel\n  def f7 = 1\nend\n"),
    ]))));
    assert_eq!(idx.toplevel_def_literal("f7", 1), Some(Scalar::Int(42)));
}

#[test]
fn cross_owner_const_call_declines() {
    // `Bar` defines `read_only?`; `Foo` does not. A `Foo.read_only?` fold must
    // DECLINE (own-class resolution — a same-name method elsewhere is never
    // adopted), even though `read_only?` has exactly one project definer.
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"class Foo\nend\n",
            b"module Bar\n  def self.read_only?\n    false\n  end\nend\n",
        ],
        &core,
    );
    assert_eq!(idx.const_singleton_literal("Foo", "read_only?"), None);
    assert_eq!(idx.const_singleton_literal("Bar", "read_only?"), Some(Scalar::Bool(false)));
}

#[test]
fn implicit_self_same_class_instance_folds() {
    // `def flag; false; end` resolves an implicit-self `flag` in the SAME
    // class to false.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class Widget\n  def flag\n    false\n  end\nend\n", &core);
    assert_eq!(
        idx.implicit_self_literal(&core, "Widget", DefKind::Instance, "flag"),
        Some(Scalar::Bool(false))
    );
}

#[test]
fn implicit_self_inherited_instance_folds() {
    // `class User < Base; Base defines flag` — an implicit-self `flag` in User
    // resolves through the ancestry to Base#flag.
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"class Base\n  def flag\n    false\n  end\nend\n",
            b"class User < Base\nend\n",
        ],
        &core,
    );
    assert_eq!(
        idx.implicit_self_literal(&core, "User", DefKind::Instance, "flag"),
        Some(Scalar::Bool(false))
    );
}

#[test]
fn implicit_self_included_module_folds() {
    // `class User; include Flaggable; Flaggable defines flag` — resolves
    // through the included module.
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"module Flaggable\n  def flag\n    false\n  end\nend\n",
            b"class User\n  include Flaggable\nend\n",
        ],
        &core,
    );
    assert_eq!(
        idx.implicit_self_literal(&core, "User", DefKind::Instance, "flag"),
        Some(Scalar::Bool(false))
    );
}

#[test]
fn implicit_self_cross_class_declines() {
    // `Widget` defines `flag`; `User` (unrelated) calls it implicitly. Even
    // with a single project definer, the fold DECLINES — `flag` is not in
    // User's ancestry (the cross-class zero-FP keystone).
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"class Widget\n  def flag\n    false\n  end\nend\n",
            b"class User\nend\n",
        ],
        &core,
    );
    assert_eq!(idx.implicit_self_literal(&core, "User", DefKind::Instance, "flag"), None);
}

#[test]
fn implicit_self_singleton_kind_folds_own_class() {
    // Inside a `def self.check`, an implicit `read_only?` resolves the OWN
    // singleton table.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Gitlab\n  module Database\n    def self.read_only?\n      false\n    end\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.implicit_self_literal(&core, "Gitlab::Database", DefKind::Singleton, "read_only?"),
        Some(Scalar::Bool(false))
    );
    // The instance table is SEPARATE — no instance `read_only?` exists.
    assert_eq!(
        idx.implicit_self_literal(&core, "Gitlab::Database", DefKind::Instance, "read_only?"),
        None
    );
}

#[test]
fn related_subclass_override_degrades_even_when_values_match() {
    // Base#flag = false, Sub < Base overrides flag = false (MATCHING value).
    // The base's literal is the DEFAULT, not what every receiver sees, so it
    // degrades to no-fold (reference `degrade_if_overridable`).
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"class Base\n  def flag\n    false\n  end\nend\n",
            b"class Sub < Base\n  def flag\n    false\n  end\nend\n",
        ],
        &core,
    );
    assert_eq!(idx.implicit_self_literal(&core, "Base", DefKind::Instance, "flag"), None);
}

#[test]
fn two_unrelated_definers_each_fold() {
    // A and B are UNRELATED modules that each define a singleton `ro? = false`.
    // Neither is an override of the other, so each still folds (the recall the
    // single-definer guard would have lost — the `force_pipeline_creation_to_
    // continue?` pair).
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"module A\n  def self.ro?\n    false\n  end\nend\n",
            b"module B\n  def self.ro?\n    false\n  end\nend\n",
        ],
        &core,
    );
    assert_eq!(idx.const_singleton_literal("A", "ro?"), Some(Scalar::Bool(false)));
    assert_eq!(idx.const_singleton_literal("B", "ro?"), Some(Scalar::Bool(false)));
}

#[test]
fn subclass_constant_singleton_declines() {
    // `Sub < Base`, only Base defines singleton `ro?`. A `Sub.ro?` call is an
    // INHERITED singleton — resolution is own-class only, so it declines
    // (reference probe 9: inherited singleton via subclass constant declines).
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"class Base\n  def self.ro?\n    false\n  end\nend\n",
            b"class Sub < Base\nend\n",
        ],
        &core,
    );
    assert_eq!(idx.const_singleton_literal("Sub", "ro?"), None);
    assert_eq!(idx.const_singleton_literal("Base", "ro?"), Some(Scalar::Bool(false)));
}

#[test]
fn union_branch_tail_declines() {
    // A method whose tail is an `if`/ternary carrier never folds (a branch
    // carrier has no single scalar leaf in this slice).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M\n  def self.ro?\n    cond ? true : nil\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.const_singleton_literal("M", "ro?"), None);
}

#[test]
fn dynamic_leaf_declines() {
    // A non-literal tail (an unresolved call) declines.
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"module M\n  def self.ro?\n    some_dynamic_thing\n  end\nend\n", &core);
    assert_eq!(idx.const_singleton_literal("M", "ro?"), None);
}

#[test]
fn shape_return_declines() {
    // An array/hash literal tail is not a scalar ⇒ decline.
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"module M\n  def self.ro?\n    [1, 2]\n  end\nend\n", &core);
    assert_eq!(idx.const_singleton_literal("M", "ro?"), None);
}

#[test]
fn explicit_return_declines_fold() {
    // Any explicit `return` in the body declines (we read only the tail).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M\n  def self.ro?\n    return true if x\n    false\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.const_singleton_literal("M", "ro?"), None);
}

#[test]
fn disagreeing_reopen_declines_fold() {
    // The same singleton method reopened with a DIFFERENT literal declines.
    let core = CoreIndex::new();
    let idx = build_many(
        &[
            b"module M\n  def self.ro?\n    false\n  end\nend\n",
            b"module M\n  def self.ro?\n    true\n  end\nend\n",
        ],
        &core,
    );
    assert_eq!(idx.const_singleton_literal("M", "ro?"), None);
}

#[test]
fn recursive_method_declines_fold() {
    // A self-recursive body (`def loopy; loopy; end`) declines via the cycle
    // guard rather than spinning.
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"module M\n  def self.loopy\n    loopy\n  end\nend\n", &core);
    assert_eq!(idx.const_singleton_literal("M", "loopy"), None);
}

// --- issue #490: the eval-block singleton-slot writers -------------------

#[test]
fn eval_block_define_singleton_method_supersedes() {
    // `V.instance_eval { define_singleton_method(:x) {} }` contests `V.x` —
    // the reference's `supersede` (`singleton_call_target`'s receiverless
    // arm reads `define_singleton_method` even outside `class <<`).
    let core = CoreIndex::new();
    for eval in ["instance_eval", "class_eval"] {
        let (_a, idx) = build_one(
            format!("module V\n  def self.x = \"s\"\nend\nV.{eval} {{ define_singleton_method(:x) {{ 1 }} }}\n")
                .as_bytes(),
            &core,
        );
        assert_eq!(idx.const_singleton_literal("V", "x"), None, "{eval}");
    }
}

#[test]
fn eval_block_singleton_class_call_supersedes() {
    // `V.{instance,class}_eval { singleton_class.alias_method :x, :y }`
    // names the slot through the bare `singleton_class` receiver, whose self
    // inside the block is `V`.
    let core = CoreIndex::new();
    for eval in ["instance_eval", "class_eval"] {
        let (_a, idx) = build_one(
            format!("module V\n  def self.x = \"s\"\nend\nV.{eval} {{ singleton_class.alias_method :x, :y }}\n")
                .as_bytes(),
            &core,
        );
        assert_eq!(idx.const_singleton_literal("V", "x"), None, "{eval}");
    }
}

#[test]
fn foreign_eval_block_leaves_the_slot() {
    // `W.instance_eval` inside `module V` contests `W.x`, not `V.x`: the
    // eval's block rebinds self to the receiver.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module V\n  def self.x = \"s\"\n  W.instance_eval { define_singleton_method(:x) { 1 } }\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Str("s".to_string()))
    );
}

#[test]
fn sclass_self_def_writes_the_owner_slot() {
    // `def self.x` inside `class <<` is not a method of the enclosing class
    // (`def_side` nil when `in_singleton_class == true`, rigor-rs #975).
    // The outer fold stays, agreeing or not; a lone inner def folds nothing.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module V\n  def self.x = \"s\"\n  class << self\n    def self.x = \"s\"\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Str("s".to_string()))
    );
    let (_a, idx) = build_one(
        b"module V\n  def self.x = \"s\"\n  class << self\n    def self.x = 1\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Str("s".to_string()))
    );
    let (_a, idx) = build_one(
        b"module V\n  class << self\n    def self.x = 1\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.const_singleton_literal("V", "x"), None);
}

#[test]
fn own_receiver_def_files_on_the_singleton() {
    // `def V.x` inside `module V` is `def_receiver_targets_lexical_self?`'s
    // match: the reference writes `V.x` from it like `def self.x`.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"module V\n  def V.x = 1\nend\n", &core);
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Int(1))
    );
    // `def V.x` inside `class << self` writes the same slot.
    let (_a, idx) = build_one(
        b"module V\n  class << self\n    def V.x = 1\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Int(1))
    );
}

#[test]
fn compound_declaration_keeps_def_receiver_lexical() {
    // #490 review finding 1 — `def_receiver_targets_lexical_self?` compares
    // the receiver against the innermost declaration's WRITTEN name:
    // `def V.x` inside `module A::V` names nothing (the written name is
    // `"A::V"`, not `"V"`), so the def is an instance def of A::V and `V.x`
    // stays uncontested.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module V\n  def self.x = \"s\"\nend\nmodule A::V\n  def V.x = 1\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Str("s".to_string()))
    );
    // And A::V's singleton holds no `x` either — the reference files the
    // def instance-side.
    assert_eq!(idx.const_singleton_literal("A::V", "x"), None);
    // The same receiver inside a `class <<` body DOES write the slot —
    // `in_singleton_class` makes `def_singleton?` unconditional.
    let (_a, idx) = build_one(
        b"module A::V\n  class << self\n    def V.x = 1\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("A::V", "x"),
        Some(Scalar::Int(1))
    );
}

#[test]
fn sclass_receiver_def_files_any_receiver() {
    // #490 review — inside `class <<`, the reference's `in_singleton_class`
    // short-circuits `def_singleton?`: `def W.x` and even `def obj.x` file
    // on the body's owner, so an earlier `def self.x` is contested.
    let core = CoreIndex::new();
    for src in [
        b"module V\n  def self.x = \"s\"\n  class << self\n    def W.x = 1\n  end\nend\n".as_slice(),
        b"module V\n  def self.x = \"s\"\n  class << self\n    def obj.x = 1\n  end\nend\n".as_slice(),
    ] {
        let (_a, idx) = build_one(src, &core);
        assert_eq!(idx.const_singleton_literal("V", "x"), None, "{src:?}");
    }
    // The slot it writes folds like any other singleton site.
    let (_a, idx) = build_one(
        b"module V\n  class << self\n    def W.x = 1\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Int(1))
    );
}

#[test]
fn foreign_context_defs_leave_the_slot() {
    // `def V.x` writes `V`'s singleton only where the reference files it —
    // not at top level, not inside a `def`, not inside a different class.
    let core = CoreIndex::new();
    for src in [
        b"module V\n  def self.x = \"s\"\nend\ndef V.x = 1\n".as_slice(),
        b"module V\n  def self.x = \"s\"\nend\ndef m\n  def V.x = 1\nend\n".as_slice(),
        b"module V\n  def self.x = \"s\"\nend\nmodule W\n  def V.x = 1\nend\n".as_slice(),
    ] {
        let (_a, idx) = build_one(src, &core);
        assert_eq!(
            idx.const_singleton_literal("V", "x"),
            Some(Scalar::Str("s".to_string())),
            "{src:?}"
        );
    }
}

#[test]
fn raise_guarded_tail_folds() {
    // A raise-guarded earlier statement leaves the tail literal foldable.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M\n  def self.ro?\n    raise \"boom\" if never\n    false\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.const_singleton_literal("M", "ro?"), Some(Scalar::Bool(false)));
}

// --- C1: constant-shadow gate --------------------------------------------

fn seg(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn toplevel_definition_shadows_everywhere() {
    // A toplevel `class Report` suppresses a bare `Report` read at ANY use
    // site (Ruby: a toplevel constant is always reachable).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class Report\nend\n", &core);
    assert!(idx.constant_shadowed("Report", &[]));
    assert!(idx.constant_shadowed("Report", &seg(&["Foo", "Bar"])));
}

#[test]
fn nested_definition_shadows_only_where_lexically_visible() {
    // `module A; module B; module Time; end; end; end` — a bare `Time` read
    // is shadowed inside `A::B::*` but RELAXES (fires) elsewhere.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module A\n  module B\n    module Time\n    end\n    class C\n    end\n  end\nend\n",
        &core,
    );
    // Visible: the defining namespace and any scope nested within it.
    assert!(idx.constant_shadowed("Time", &seg(&["A", "B"])));
    assert!(idx.constant_shadowed("Time", &seg(&["A", "B", "C"])));
    // NOT visible: a sibling namespace, an outer scope, or the toplevel.
    assert!(!idx.constant_shadowed("Time", &seg(&["A"])));
    assert!(!idx.constant_shadowed("Time", &seg(&["A", "Z"])));
    assert!(!idx.constant_shadowed("Time", &[]));
    // A different bare name the project never defines is never shadowed.
    assert!(!idx.constant_shadowed("Time", &seg(&["Other"])));
}

#[test]
fn harvests_single_literal_constant_lexically() {
    // `class K; R = 1..1024; A = [:a]; N = 42; end` — each is harvested and
    // visible from within `K`, not from an unrelated scope.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class K\n  A = [1, 2]\n  N = 42\n  S = \"hi\"\nend\n",
        &core,
    );
    // Visible inside `K`.
    assert_eq!(
        idx.literal_constant("N", &seg(&["K"]), _a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(42)))
    );
    assert!(matches!(idx.literal_constant("A", &seg(&["K"]), _a.file_key()), Some(ConstLit::Tuple(_))));
    assert_eq!(
        idx.literal_constant("S", &seg(&["K"]), _a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Str("hi".into())))
    );
    // NOT visible from an unrelated namespace or the toplevel.
    assert_eq!(idx.literal_constant("N", &[], _a.file_key()), None);
    assert_eq!(idx.literal_constant("N", &seg(&["Other"]), _a.file_key()), None);
}

/// Upstream #540 (`fc3b8b42`) — a literal-shape constant the FILE mutates is
/// harvested `Dynamic`-wrapped, so a read stops folding through the shape.
#[test]
fn mutated_literal_constants_are_widened() {
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"LN = [true]\nUNTOUCHED = [true]\nFROZEN = [true].freeze\n\
          def m\n  LN[0] = false\nend\ndef n\n  UNTOUCHED.each { |x| x }\nend\n",
        &core,
    );
    // The mutated one floors its shape to `Dynamic[Array[untyped]]`, as
    // `MutatedCarrierWidening.census_mutated_type` does.
    assert_eq!(
        idx.literal_constant("LN", &[], a.file_key()),
        Some(&ConstLit::Widened(Box::new(ConstLit::Nominal {
            class: "Array".into(),
            args: vec![ConstLit::Untyped],
        })))
    );
    // A non-mutating call (`each`) and `.freeze` leave the fold alone.
    assert!(matches!(
        idx.literal_constant("UNTOUCHED", &[], a.file_key()),
        Some(ConstLit::Tuple(_))
    ));
    assert!(matches!(
        idx.literal_constant("FROZEN", &[], a.file_key()),
        Some(ConstLit::Tuple(_))
    ));
}

/// Upstream #3264 (`MutatedElementCensus.widen`): an element mutation widens
/// only the reached element, preserving the tuple's arity and sibling pins.
#[test]
fn element_mutation_widens_only_the_reached_element() {
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"S = [\"a\", \"b\"]\ndef m = S[0] << \"x\"\n\
          I = [1]\ndef n = I[0] << 3\n\
          H = { a: \"x\", b: \"y\" }\ndef h = H[:a] << \"z\"\n\
          L = [\"a\", \"b\"]\ndef l = L.last << \"z\"\n",
        &core,
    );
    let widened_string = ConstLit::Widened(Box::new(ConstLit::Nominal {
        class: "String".into(),
        args: Vec::new(),
    }));
    assert_eq!(
        idx.literal_constant("S", &[], a.file_key()),
        Some(&ConstLit::Tuple(vec![
            widened_string.clone(),
            ConstLit::Scalar(Scalar::Str("b".into())),
        ]))
    );
    // An immutable element (`Integer#<<` shifts) keeps its pin.
    assert_eq!(
        idx.literal_constant("I", &[], a.file_key()),
        Some(&ConstLit::Tuple(vec![ConstLit::Scalar(Scalar::Int(1))]))
    );
    // Hash: only `:a`'s value widens; `:b` keeps its pin.
    assert_eq!(
        idx.literal_constant("H", &[], a.file_key()),
        Some(&ConstLit::Hash(vec![
            (ShapeKey::Sym("a".into()), widened_string.clone()),
            (ShapeKey::Sym("b".into()), ConstLit::Scalar(Scalar::Str("y".into()))),
        ]))
    );
    // `last` is its own step, not `-1`: it reaches the final slot only.
    assert_eq!(
        idx.literal_constant("L", &[], a.file_key()),
        Some(&ConstLit::Tuple(vec![
            ConstLit::Scalar(Scalar::Str("a".into())),
            widened_string,
        ]))
    );
}

/// The census resolves a BARE receiver through every lexical candidate, and
/// a `A::B` PATH receiver through the name as written. Same-file only.
#[test]
fn mutation_census_candidates_and_file_scope() {
    let core = CoreIndex::new();
    // A bare `T[0] = 1` inside `module Outer` widens `Outer::T` AND a
    // toplevel `T`; the path spelling widens only `Outer::T`.
    let (a, idx) = build_one(
        b"module Outer\n  T = [true]\n  def self.m\n    T[0] = false\n  end\nend\nT = [1]\n",
        &core,
    );
    assert!(matches!(
        idx.literal_constant("T", &seg(&["Outer"]), a.file_key()),
        Some(ConstLit::Widened(_))
    ));
    // A mutation in ANOTHER file must not widen this file's fold.
    let mutator = lower_src(b"def m\n  XF[0] = false\nend\n");
    let holder = lower_src(b"XF = [true]\n");
    let idx = SourceIndex::build_project(&[&holder, &mutator], &core);
    assert!(matches!(
        idx.literal_constant("XF", &[], holder.file_key()),
        Some(ConstLit::Tuple(_))
    ));
}

#[test]
fn cross_namespace_constant_not_folded() {
    // `module Expirable; DAYS = 7; end` — `DAYS` is NOT visible from an
    // unrelated `class Consumer` (the app/models concern-constant FP shape).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Expirable\n  DAYS = 7\nend\nclass Consumer\n  D2 = 9\nend\n",
        &core,
    );
    // Visible only within its own namespace.
    assert_eq!(
        idx.literal_constant("DAYS", &seg(&["Expirable"]), _a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(7)))
    );
    assert_eq!(idx.literal_constant("DAYS", &seg(&["Consumer"]), _a.file_key()), None);
    assert_eq!(idx.literal_constant("DAYS", &[], _a.file_key()), None);
}

/// rigor-rs#906 — one namespace unifies across its spellings: the C5
/// visibility compare runs at the joined-STRING level, so a compact write
/// chain (`class A::B` records `["A::B"]`) is visible at a deep use site
/// (`["A", "B", "C"]`) and a deep write chain at a compact use site — the
/// reference's string-keyed in-source table answers either spelling through
/// the other. The use side stays ATOMIC: a compact `class Float::Sub`
/// consults only `Float::Sub::X`, never `Float::X` (the rigor-rs#878 round-1
/// FP shape, oracle-silent).
#[test]
fn literal_constant_unifies_compact_and_deep_spellings() {
    let core = CoreIndex::new();
    // Compact write, deep use (the brief's row 1), at depth and one deeper.
    let (a, idx) = build_one(
        b"class A::B\n  K = 9\nend\nclass A\n  module B\n    class C\n      K\n    end\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.literal_constant("K", &seg(&["A", "B"]), a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(9)))
    );
    assert_eq!(
        idx.literal_constant("K", &seg(&["A", "B", "C"]), a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(9)))
    );
    // Not visible at the toplevel or from an unrelated namespace.
    assert_eq!(idx.literal_constant("K", &[], a.file_key()), None);
    assert_eq!(idx.literal_constant("K", &seg(&["Q"]), a.file_key()), None);

    // Deep write, compact use (the brief's row 2).
    let (b, idx) = build_one(
        b"class A\n  module B\n    J = 7\n  end\nend\nclass A::B\n  J\nend\n",
        &core,
    );
    assert_eq!(
        idx.literal_constant("J", &seg(&["A::B"]), b.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(7)))
    );

    // The use side stays atomic: a compact `Float::Sub` use site does not
    // see `module Float`'s write, while the deep spelling does (the
    // must-still-fire control).
    let (c, idx) = build_one(
        b"module Float\n  DIG = 1\nend\nclass Float::Sub\n  DIG\nend\n",
        &core,
    );
    assert_eq!(idx.literal_constant("DIG", &seg(&["Float::Sub"]), c.file_key()), None);
    assert_eq!(
        idx.literal_constant("DIG", &seg(&["Float", "Sub"]), c.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(1)))
    );
}

/// rigor-rs#906 — innermost-wins across spellings: among visible entries the
/// DEEPEST joined path wins (the reference walks its nesting innermost
/// first), and the as-written entry count is no measure of depth — a compact
/// `class M::N` write is depth 2 and beats a toplevel write of the same bare
/// name where both are visible.
#[test]
fn literal_constant_innermost_wins_across_spellings() {
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"K = 1\nclass M::N\n  K = \"s\"\nend\nmodule M\n  class N\n    K\n  end\nend\nK\n",
        &core,
    );
    // Both entries visible inside `M::N`; the compact write's joined path
    // (depth 2) beats the toplevel write (depth 0).
    assert_eq!(
        idx.literal_constant("K", &seg(&["M", "N"]), a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Str("s".into())))
    );
    // At the toplevel only the toplevel write is visible.
    assert_eq!(
        idx.literal_constant("K", &[], a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(1)))
    );
}

/// rigor-rs#906 — the qualified twin: a fully-qualified read passes the SAME
/// joined-path visibility filter, so a compact write chain resolves through
/// a deep use site, and a path read from an unrelated or shallower scope
/// still declines.
#[test]
fn qualified_literal_constant_unifies_spellings() {
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"class A::B\n  K = 9\nend\nmodule A\n  class B\n    A::B::K\n  end\nend\n",
        &core,
    );
    assert_eq!(
        idx.qualified_literal_constant("A::B::K", &seg(&["A", "B"]), a.file_key()),
        Some(&ConstLit::Scalar(Scalar::Int(9)))
    );
    // Toplevel path read and an unrelated namespace still decline.
    assert_eq!(idx.qualified_literal_constant("A::B::K", &[], a.file_key()), None);
    let (_c, idx) = build_one(b"class Q::R\n  Z = 1\nend\nmodule Q\n  Q::R::Z\nend\n", &core);
    assert_eq!(idx.qualified_literal_constant("Q::R::Z", &seg(&["Q"]), _c.file_key()), None);
}

#[test]
fn multiple_assignment_declines_harvest() {
    // A constant written twice (same qualified name) is ambiguous ⇒ declined.
    let core = CoreIndex::new();
    let (_a, idx) =
        build_one(b"class K\n  M = 1\n  M = 2\nend\n", &core);
    assert_eq!(idx.literal_constant("M", &seg(&["K"]), _a.file_key()), None);
}

#[test]
fn class_name_collision_declines_harvest() {
    // `Widget = [1]` where `class Widget` also exists ⇒ declined (a constant
    // is never a class; the class/source path owns that name).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class Widget\nend\nWidget = [1]\n",
        &core,
    );
    assert_eq!(idx.literal_constant("Widget", &[], _a.file_key()), None);
}

#[test]
fn range_constant_harvests_as_range() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class K\n  R = 1..1024\nend\n", &core);
    assert_eq!(
        idx.literal_constant("R", &seg(&["K"]), _a.file_key()),
        Some(&ConstLit::Range(
            rigor_types::RangeScalar::new(
                Some(Scalar::Int(1)),
                Some(Scalar::Int(1024)),
                false
            )
            .unwrap()
        ))
    );
}

// --- slice B: partially-literal containers ⇒ INERT bare nominals ----------

#[test]
fn partially_literal_containers_harvest_as_bare_nominals() {
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"class K\n  LAM = { c: ->(_x) { 1 } }.freeze\n  DYN = [1, unknown_zzz, 2].freeze\n  \
          SPLAT_H = { a: 1, **unknown_zzz }.freeze\n  DYNKEY = { a: 1, unknown_zzz => 2 }.freeze\n  \
          SPLAT_A = [*unknown_zzz].freeze\n  INTERP = [\"a\", \"b#{1}\"].freeze\n  \
          CHAIN = [1, \"x\".upcase].freeze\nend\n",
        &core,
    );
    let k = seg(&["K"]);
    for name in ["LAM", "SPLAT_H", "DYNKEY"] {
        assert_eq!(
            idx.literal_constant(name, &k, a.file_key()),
            Some(&ConstLit::BareHash),
            "{name} should harvest as a bare Hash nominal"
        );
    }
    for name in ["DYN", "SPLAT_A", "INTERP", "CHAIN"] {
        assert_eq!(
            idx.literal_constant(name, &k, a.file_key()),
            Some(&ConstLit::BareArray),
            "{name} should harvest as a bare Array nominal"
        );
    }
}

#[test]
fn fully_literal_harvest_is_unchanged_by_the_widening() {
    // The value-pinned rendering must not regress: a fully-literal container
    // still harvests as Tuple/Hash, and the EMPTY literals keep their
    // zero-size shapes (`[]` / `{}` fold projections off them).
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"class K\n  T = [1, 2].freeze\n  H = { a: 1 }.freeze\n  E = [].freeze\n  \
          EH = {}.freeze\n  R = 1..9\nend\n",
        &core,
    );
    let k = seg(&["K"]);
    assert!(matches!(idx.literal_constant("T", &k, a.file_key()), Some(ConstLit::Tuple(v)) if v.len() == 2));
    assert!(matches!(idx.literal_constant("H", &k, a.file_key()), Some(ConstLit::Hash(m)) if m.len() == 1));
    assert_eq!(idx.literal_constant("E", &k, a.file_key()), Some(&ConstLit::Tuple(vec![])));
    assert_eq!(idx.literal_constant("EH", &k, a.file_key()), Some(&ConstLit::Hash(vec![])));
    assert!(matches!(
        idx.literal_constant("R", &k, a.file_key()),
        Some(ConstLit::Range(r)) if r.begin() == Some(&Scalar::Int(1)) && r.end() == Some(&Scalar::Int(9))
    ));
}

#[test]
fn a_nested_partial_container_degrades_only_the_inner_level() {
    // `{ a: [->(){}] }` keeps its OUTER shape (the key is static) and puts a
    // bare `Array` in the slot — the reference has `{ a: [Proc] }` there, so
    // `H[:a].zzz` fires in both engines (same class, sharper rendering in
    // the oracle). Verified against the oracle in fixture 92.
    let core = CoreIndex::new();
    let (a, idx) = build_one(b"class K\n  N = { a: [->() { 1 }] }.freeze\nend\n", &core);
    let Some(ConstLit::Hash(members)) = idx.literal_constant("N", &seg(&["K"]), a.file_key())
    else {
        panic!("expected an outer Hash shape");
    };
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].1, ConstLit::BareArray);
}

#[test]
fn non_container_rhs_still_declines() {
    // Slice B widens the CONTAINER arms only. A call chain, a bare constant
    // read, a lambda and a `Class.new` still decline (a chain-valued
    // constant is slice C's question, assessed separately).
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"class K\n  CH = %w[a b].map.with_index.to_h.freeze\n  CR = OTHER_ZZZ\n  \
          L = ->(_x) { 1 }\n  C = Class.new(StandardError)\nend\n",
        &core,
    );
    let k = seg(&["K"]);
    for name in ["CH", "CR", "L", "C"] {
        assert_eq!(idx.literal_constant(name, &k, a.file_key()), None, "{name}");
    }
}

#[test]
fn multiple_assignment_still_declines_a_partial_container() {
    // The reference UNIONS duplicate assignments; C5's single-assignment
    // gate is a strict under-emit and slice B keeps it unchanged.
    let core = CoreIndex::new();
    let (a, idx) = build_one(
        b"class K\n  M = { c: ->(_x) { 1 } }\n  M = [1, 2]\nend\n",
        &core,
    );
    assert_eq!(idx.literal_constant("M", &seg(&["K"]), a.file_key()), None);
}

// --- slice A: PER-FILE constant-value consumption -------------------------

#[test]
fn constant_value_is_consumed_only_in_the_assigning_file() {
    // The reference rebuilds its in-source constant-value table per file
    // (`ScopeIndexer#build_in_source_constants` walks ONE file's root), so a
    // same-namespace read in another file resolves nothing there. Probed:
    // `module M; class C; L = [1, 2].freeze` in `a.rb`, `L.frobnicate_zzz`
    // inside the same `M::C` in `b.rb` — reference silent, rigor-rs fired.
    let core = CoreIndex::new();
    let a0 = lower_src(b"module M\n  class C\n    L = [1, 2].freeze\n  end\nend\n");
    let a1 = lower_src(b"module M\n  class C\n    def go; L; end\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    // Same file as the assignment: still folds (the harvest is unchanged).
    assert!(matches!(
        idx.literal_constant("L", &seg(&["M", "C"]), a0.file_key()),
        Some(ConstLit::Tuple(_))
    ));
    // The USE file did not assign it ⇒ no value, even though the namespace
    // matches exactly.
    assert_eq!(idx.literal_constant("L", &seg(&["M", "C"]), a1.file_key()), None);
}

#[test]
fn qualified_constant_value_is_consumed_only_in_the_assigning_file() {
    // Stage 2e is a pure SPELLING of the same harvest, so it inherits the
    // per-file gate. `M::C::L` read from inside `M::C` in another file.
    let core = CoreIndex::new();
    let a0 = lower_src(b"module M\n  class C\n    L = [1, 2].freeze\n  end\nend\n");
    let a1 = lower_src(b"module M\n  class C\n    def go; M::C::L; end\n  end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert!(matches!(
        idx.qualified_literal_constant("M::C::L", &seg(&["M", "C"]), a0.file_key()),
        Some(ConstLit::Tuple(_))
    ));
    assert_eq!(
        idx.qualified_literal_constant("M::C::L", &seg(&["M", "C"]), a1.file_key()),
        None
    );
}

#[test]
fn toplevel_constant_value_is_still_per_file() {
    // Probed with a `require_relative` in place: the reference is silent on
    // BOTH a container and a scalar read cross-file, so the gate is about
    // the FILE, not about namespace visibility or require reachability.
    let core = CoreIndex::new();
    let a0 = lower_src(b"TOPL = [1, 2].freeze\nSCAL = 5\n");
    let a1 = lower_src(b"require_relative \"a\"\nclass K\n  def go; TOPL; SCAL; end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    assert!(idx.literal_constant("TOPL", &seg(&["K"]), a0.file_key()).is_some());
    assert!(idx.literal_constant("SCAL", &seg(&["K"]), a0.file_key()).is_some());
    assert_eq!(idx.literal_constant("TOPL", &seg(&["K"]), a1.file_key()), None);
    assert_eq!(idx.literal_constant("SCAL", &seg(&["K"]), a1.file_key()), None);
}

#[test]
fn env_negative_check_stays_file_agnostic() {
    // Non-goal guard: slice A must not let the stage-2b `ENV` arm start
    // firing where it used to decline. Its decline predicate is
    // `literal_constant_visible_any_file`, which ignores the use file — a
    // project `ENV = { a: 1 }` in ANOTHER file still declines the arm.
    let core = CoreIndex::new();
    let a0 = lower_src(b"ENV = { a: 1 }.freeze\n");
    let a1 = lower_src(b"class K\n  def go; ENV; end\nend\n");
    let idx = SourceIndex::build_project(&[&a0, &a1], &core);
    // The per-file TYPING gate declines in the reading file …
    assert_eq!(idx.literal_constant("ENV", &seg(&["K"]), a1.file_key()), None);
    // … but the 2b decline predicate still sees it from either file.
    assert!(idx.literal_constant_visible_any_file("ENV", &seg(&["K"])));
    assert!(idx.literal_constant_visible_any_file("ENV", &[]));
    // And the coarser project-write set (the arm's other decline) is
    // unaffected by slice A.
    assert!(idx.project_writes_constant("ENV"));
}

#[test]
fn lexical_scopes_records_qualified_spans() {
    // The per-file lexical scope table qualifies nested class/module bodies
    // so a use-site prefix can be recovered by span containment.
    let ast = lower_src(
        b"module A\n  module B\n    class C\n    end\n  end\nend\n",
    );
    let scopes = lexical_scopes(&ast);
    let quals: Vec<Vec<String>> = scopes.iter().map(|(_, q)| q.clone()).collect();
    assert!(quals.contains(&seg(&["A"])));
    assert!(quals.contains(&seg(&["A", "B"])));
    assert!(quals.contains(&seg(&["A", "B", "C"])));
    // Innermost scope has the narrowest span (nested last).
    assert_eq!(scopes.len(), 3);
}

#[test]
fn method_body_spans_are_method_defs_only() {
    // Every `def` body (instance and singleton) contributes a span; a
    // `class << self` body does not (it is a CLASS scope, not a method one).
    let ast = lower_src(
        b"class K\n  def a; 1; end\n  def self.b; 2; end\n  class << self\n    def c; 3; end\n  end\nend\n",
    );
    // `a`, `self.b`, and the `c` inside `class << self` = 3 method defs; the
    // singleton-class body itself is excluded.
    assert_eq!(method_body_spans(&ast).len(), 3);
    assert!(method_body_spans(&lower_src(b"x = 1\n")).is_empty());
}

#[test]
fn project_declares_method_sees_nested_defs() {
    // A reopened CORE class contributes methods RBS cannot know about, and a
    // def nested in a block or a conditional counts — the reference's
    // `Scope#discovered_method?` is keyed by qualified class over every def
    // in the body, not just its direct children.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class String\n  def direct; 1; end\n  [1].each do\n    def in_block; 2; end\n  end\n  if true\n    def in_if; 3; end\n  end\nend\n",
        &core,
    );
    assert!(idx.project_declares_method(None, "String", "direct"));
    assert!(idx.project_declares_method(None, "String", "in_block"));
    assert!(idx.project_declares_method(None, "String", "in_if"));
    assert!(!idx.project_declares_method(None, "String", "never_defined"));
    // Keyed by the QUALIFIED name — a nested class does not leak outward.
    let (_b, idx2) = build_one(
        b"module Outer\n  class Inner\n    def only_here; 1; end\n  end\nend\n",
        &core,
    );
    assert!(idx2.project_declares_method(None, "Outer::Inner", "only_here"));
    assert!(!idx2.project_declares_method(None, "Outer", "only_here"));
    assert!(!idx2.project_declares_method(None, "Inner", "only_here"));
}

#[test]
fn mutated_params_are_position_aware() {
    // `def m(x, a); a << 1; end` records index 1 ONLY: passing a local at
    // position 0 must not widen it (probed against the oracle).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"def m(x, a)\n  a << 1\nend\n", &core);
    assert!(idx.method_mutates_param("m", 1));
    assert!(!idx.method_mutates_param("m", 0));
    // A mutator on a DIFFERENT local records nothing.
    let (_b, idx2) = build_one(b"def n(a)\n  b = []\n  b << 1\n  a.size\nend\n", &core);
    assert!(!idx2.method_mutates_param("n", 0));
    // A non-mutating call on the param records nothing.
    let (_c, idx3) = build_one(b"def p(a)\n  a.size\nend\n", &core);
    assert!(!idx3.method_mutates_param("p", 0));
    // An unknown method name is never mutating.
    assert!(!idx.method_mutates_param("totally_unknown", 0));
}

#[test]
fn toplevel_defs_include_receiver_bearing_defs() {
    // The reference keys a def with an EMPTY lexical prefix under its
    // `<toplevel>` table unless the receiver is `self`, so `def IO.foo`
    // resolves a later bare `foo` and `def self.bar` does not.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"def IO.recv_def; 1; end\ndef self.self_def; 2; end\ndef plain_def; 3; end\n",
        &core,
    );
    assert!(idx.is_toplevel_def(None, "recv_def"));
    assert!(idx.is_toplevel_def(None, "plain_def"));
    assert!(!idx.is_toplevel_def(None, "self_def"));
    // Inside a class body the lexical prefix is non-empty ⇒ not toplevel.
    let (_b, idx2) = build_one(b"class K\n  def self.klass_singleton; 1; end\nend\n", &core);
    assert!(!idx2.is_toplevel_def(None, "klass_singleton"));
}

// --- issue #141: receiver-eval def attribution (upstream `fb781023`) ----

#[test]
fn class_eval_def_belongs_to_receiver_not_toplevel() {
    // The motivating bug: `Minitest::Test.class_eval { def expect }` put
    // `expect` in the project-wide toplevel table, silently resolving
    // every unrelated bare `expect(...)`. The def belongs to the
    // receiver.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class Minitest::Test\nend\nMinitest::Test.class_eval do\n  def expect; 1; end\nend\n",
        &core,
    );
    assert!(!idx.is_toplevel_def(None, "expect"));
    assert!(idx.project_declares_method(None, "Minitest::Test", "expect"));
}

#[test]
fn eval_receiver_resolution_variants() {
    let core = CoreIndex::new();
    // An undeclared receiver still names itself: `Missing.class_eval`
    // files under `Missing` (the as-written fallback), never toplevel.
    let (_a, idx) = build_one(b"Missing.class_eval do\n  def m; 1; end\nend\n", &core);
    assert!(!idx.is_toplevel_def(None, "m"));
    assert!(idx.project_declares_method(None, "Missing", "m"));
    // A DYNAMIC receiver (a local) names nothing: the block's def files
    // nowhere — not toplevel, not the enclosing lexical class.
    let (_b, idx2) = build_one(
        b"class Outer\n  def setup(x)\n    x.class_eval do\n      def leaked; 1; end\n    end\n  end\nend\n",
        &core,
    );
    assert!(!idx2.is_toplevel_def(None, "leaked"));
    assert!(!idx2.project_declares_method(None, "Outer", "leaked"));
    // Receiver resolution is through the LEXICAL nesting only —
    // `Module.nesting` does not change under `class_eval`, so a `B`
    // inside `A.class_eval` names `B`, not `A::B` (the as-written
    // fallback when no rung declares it).
    let (_c, idx3) = build_one(
        b"class A\n  class B\n  end\nend\nA.class_eval do\n  B.class_eval do\n    def deep; 1; end\n  end\nend\n",
        &core,
    );
    assert!(!idx3.is_toplevel_def(None, "deep"));
    assert!(idx3.project_declares_method(None, "B", "deep"));
    // When the lexical nesting does declare the rung it wins: `B` under
    // `class A` resolves to `A::B`.
    let (_d, idx4) = build_one(
        b"class A\n  class B\n  end\n  B.class_eval do\n    def deep; 1; end\n  end\nend\n",
        &core,
    );
    assert!(!idx4.is_toplevel_def(None, "deep"));
    assert!(idx4.project_declares_method(None, "A::B", "deep"));
}

#[test]
fn instance_eval_def_is_singleton_side() {
    // `X.instance_eval { def m }` binds `X.m` — singleton side
    // (`kind = :singleton`). The port's existence table answers
    // `:instance` queries only, so the name files NOWHERE — an instance
    // call `x.sm` must still witness absent (Blocking-3 fix) — and it is
    // never toplevel even for `X == Object`.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class X; end\nX.instance_eval do\n  def sm; 1; end\nend\nObject.instance_eval do\n  def osm; 1; end\nend\n",
        &core,
    );
    assert!(!idx.is_toplevel_def(None, "sm"));
    assert!(!idx.project_declares_method(None, "X", "sm"));
    assert!(!idx.is_toplevel_def(None, "osm"));
    assert!(!idx.project_declares_method(None, "Object", "osm"));
}

#[test]
fn object_class_eval_def_stays_toplevel() {
    // The Object collapse: instance-side defs owned by `Object` are the
    // toplevel methods. `Object.class_eval { def m }` keeps `m`
    // bare-callable; `Object.instance_eval`, `class << self` inside one,
    // and a self-targeting `def Object.m` are singleton-side and do not.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"Object.class_eval do\n  def via_eval; 1; end\nend\nObject.class_exec do\n  def via_exec; 1; end\nend\n",
        &core,
    );
    assert!(idx.is_toplevel_def(None, "via_eval"));
    assert!(idx.is_toplevel_def(None, "via_exec"));
    let (_b, idx2) = build_one(
        b"Object.class_eval do\n  class << self\n    def oss; 1; end\n  end\n  def Object.orecv; 1; end\nend\n",
        &core,
    );
    assert!(!idx2.is_toplevel_def(None, "oss"));
    assert!(!idx2.is_toplevel_def(None, "orecv"));
    // The self-targeting receiver def is `:singleton` kind — filed
    // nowhere, so an `Object.new.orecv` call witnesses absent.
    assert!(!idx2.project_declares_method(None, "Object", "orecv"));
    // Kernel / BasicObject get NO collapse — instance methods under them
    // are not bare-callable (oracle: `helper_kern` / `helper_bo` fire).
    let (_c, idx3) = build_one(
        b"Kernel.class_eval do\n  def helper_kern; 1; end\nend\nBasicObject.class_eval do\n  def helper_bo; 1; end\nend\n",
        &core,
    );
    assert!(!idx3.is_toplevel_def(None, "helper_kern"));
    assert!(!idx3.is_toplevel_def(None, "helper_bo"));
}

#[test]
fn singleton_class_body_defs_are_singleton_side() {
    // `class << C` binds defs on `C`'s singleton — the names file
    // NOWHERE in the instance-side tables (`kind = :singleton`), never
    // toplevel; the same inside `Object.class_eval` does not collapse.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class C; end\nclass << C\n  def csing; 1; end\nend\n",
        &core,
    );
    assert!(!idx.is_toplevel_def(None, "csing"));
    assert!(!idx.project_declares_method(None, "C", "csing"));
    // `class << self` inside a class body: the self prefix is `D`.
    let (_b, idx2) = build_one(
        b"class D\n  class << self\n    def dsing; 1; end\n  end\nend\n",
        &core,
    );
    assert!(!idx2.is_toplevel_def(None, "dsing"));
    assert!(!idx2.project_declares_method(None, "D", "dsing"));
}

#[test]
fn rooted_eval_receiver_ignores_lexical_nesting() {
    // Blocking-2 — `Source::ConstantPath.rooted?`: a `::`-spelled receiver
    // re-anchors at the top level BEFORE the lexical walk, so `::String`
    // inside `module A` names `String`, while a bare `String` rung still
    // resolves through the file's own lexical declarations.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module A
  ::String.class_eval do
    def rm; 1; end
  end
end
",
        &core,
    );
    assert!(idx.project_declares_method(None, "String", "rm"));
    assert!(!idx.project_declares_method(None, "A::String", "rm"));
    // Lexical control: a bare `String` under `module A` where the file
    // declares `A::String` names `A::String`, not the core class.
    let (_b, idx2) = build_one(
        b"class A::String
end
module A
  String.class_eval do
    def lm; 1; end
  end
end
",
        &core,
    );
    assert!(idx2.project_declares_method(None, "A::String", "lm"));
    assert!(!idx2.project_declares_method(None, "String", "lm"));
    // `class << ::C` resolves rooted too.
    let (_c, idx3) = build_one(
        b"module A
  class << ::String
    def rs; 1; end
  end
end
",
        &core,
    );
    // Singleton side — files nowhere in the instance table.
    assert!(!idx3.project_declares_method(None, "String", "rs"));
    assert!(!idx3.project_declares_method(None, "A::String", "rs"));
}

#[test]
fn singleton_defs_do_not_pollute_instance_table() {
    // Blocking-3 — `kind = :singleton` names (`def self.x`, `class <<`,
    // `instance_eval` defs, a self-targeting receiver def) file NOWHERE
    // in the instance-kind existence tables, so `obj.m` still witnesses
    // absent (the reference's `discovered_method?(:instance)` never sees
    // them either).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class String
  def self.sing1; 1; end
end
Float.instance_eval do
  def sing2; 1; end
end
class Array
  class << self
    def sing3; 1; end
  end
end
",
        &core,
    );
    assert!(!idx.project_declares_method(None, "String", "sing1"));
    assert!(!idx.project_declares_method(None, "Float", "sing2"));
    assert!(!idx.project_declares_method(None, "Array", "sing3"));
    // The instance-side control still files.
    let (_b, idx2) = build_one(
        b"class String
  def inst1; 1; end
end
",
        &core,
    );
    assert!(idx2.project_declares_method(None, "String", "inst1"));
}

/// rigor-rs#186 — the singleton-side def table: `instance_eval` /
/// `instance_exec` defs, module-level accessor macros on both sides, and a
/// bare `module_function` toggle all answer on the owner's singleton. A
/// `class_eval` def stays instance-side.
#[test]
fn singleton_def_table_files_eval_and_module_macros_186() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"String.instance_eval { def ie = 1 }\n\
          String.instance_exec { def iex = 1 }\n\
          String.class_eval { def ce = 1 }\n\
          class C\n\
            mattr_accessor :foo\n\
            cattr_accessor :bar\n\
            class_attribute :baz\n\
          end\n\
          module M\n\
            module_function\n\
            def mf = 1\n\
          end\n",
        &core,
    );
    let singleton_has = |owner: &str, name: &str| {
        idx.singleton_methods
            .get(owner)
            .is_some_and(|m| m.contains(name))
    };
    assert!(singleton_has("String", "ie"));
    assert!(singleton_has("String", "iex"));
    assert!(!singleton_has("String", "ce"));
    assert!(idx.project_declares_method(None, "String", "ce"));
    assert!(singleton_has("C", "foo"));
    assert!(singleton_has("C", "foo="));
    assert!(singleton_has("C", "bar"));
    assert!(singleton_has("C", "baz"));
    assert!(singleton_has("C", "baz="));
    assert!(singleton_has("C", "baz?"));
    assert!(singleton_has("M", "mf"));
    assert!(!singleton_has("String", "nope"));
}

/// rigor-rs#186 — a named `module_function :m` copy (the reference's
/// `record_module_function_names`) files only the receiverless `def m`
/// written earlier in the SAME body, and declines when an intervening
/// statement may rebind `m`. It lives in its own table, not
/// `singleton_methods` (the reference does not add it to `discovered_methods`).
#[test]
fn named_module_function_copy_table_186() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M\n\
            def mf = 1\n\
            module_function :mf\n\
          end\n",
        &core,
    );
    assert!(idx.project_declares_module_function_singleton("M", "mf"));
    assert!(!idx.project_declares_singleton_method("M", "mf"));

    // Call before the def, or in a separate reopening: no copy.
    for (label, src) in [
        ("before", &b"module M\n  module_function :mf\n  def mf = 1\nend\n"[..]),
        ("reopen", &b"module M\n  def mf = 1\nend\nmodule M\n  module_function :mf\nend\n"[..]),
        ("string-ok", &b"module M\n  def mf = 1\n  module_function \"mf\"\nend\n"[..]),
        ("implicit-rescue", &b"module M\n  def mf = 1\n  module_function :mf\nrescue\nend\n"[..]),
        ("other-name", &b"module M\n  def mf = 1\n  module_function :other\nend\n"[..]),
    ] {
        let (_ast, idx) = build_one(src, &core);
        let expected = label == "string-ok" || label == "implicit-rescue";
        assert_eq!(
            idx.project_declares_module_function_singleton("M", "mf"),
            expected,
            "{label}"
        );
    }

    // An intervening rebinding of the same name declines the copy; one
    // that rebinds a different name does not.
    for (label, src, expected) in [
        (
            "attr-same",
            &b"module M\n  def mf = 1\n  attr_reader :mf\n  module_function :mf\nend\n"[..],
            false,
        ),
        (
            "attr-other",
            &b"module M\n  def mf = 1\n  attr_reader :other\n  module_function :mf\nend\n"[..],
            true,
        ),
        (
            "alias-same",
            &b"module M\n  def mf = 1\n  alias mf g\n  module_function :mf\nend\n"[..],
            false,
        ),
        (
            "define-method-same",
            &b"module M\n  def mf = 1\n  define_method(:mf) {}\n  module_function :mf\nend\n"[..],
            false,
        ),
        (
            "nonliteral-define",
            &b"module M\n  def mf = 1\n  define_method(name) {}\n  module_function :mf\nend\n"[..],
            false,
        ),
        (
            "nested-def",
            &b"module M\n  def mf = 1\n  if $x\n    def mf = 2\n  end\n  module_function :mf\nend\n"[..],
            false,
        ),
        (
            "nested-class-def",
            &b"module M\n  def mf = 1\n  class Inner\n    def mf = 2\n  end\n  module_function :mf\nend\n"[..],
            true,
        ),
    ] {
        let (_ast, idx) = build_one(src, &core);
        assert_eq!(
            idx.project_declares_module_function_singleton("M", "mf"),
            expected,
            "{label}"
        );
    }
}

#[test]
fn orphan_arena_defs_file_under_span_context() {
    // Blocking-1 — defs lowered into the arena without a
    // `def_walk_children` edge (range endpoints are lowered for
    // reachability then dropped) still file under the context their span
    // sits in; the reference's `compact_child_nodes` walk reaches every
    // Prism child.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"(def rlo; 0; end)..(def rhi; 9; end)
",
        &core,
    );
    assert!(idx.is_toplevel_def(None, "rlo"));
    assert!(idx.is_toplevel_def(None, "rhi"));
    // Under an eval block the same orphan lands on the receiver.
    let (_b, idx2) = build_one(
        b"String.class_eval do
  x = (def ev_orph; 1; end)..2
end
",
        &core,
    );
    assert!(idx2.project_declares_method(None, "String", "ev_orph"));
    // Inside a class body the orphan is an instance method.
    let (_c, idx3) = build_one(
        b"class K
  y = (def km_orph; 1; end)..2
end
",
        &core,
    );
    assert!(idx3.project_declares_method(None, "K", "km_orph"));
    // A def inside another def's span files nowhere — the reference's
    // DefNode arm never descends.
    let (_d, idx4) = build_one(
        b"def outer_orph
  (def in_range_orph; 1; end)..2
end
",
        &core,
    );
    assert!(idx4.is_toplevel_def(None, "outer_orph"));
    assert!(!idx4.is_toplevel_def(None, "in_range_orph"));
    // Under an orphan singleton context the def files nowhere (singleton
    // side), not the enclosing class.
    let (_e, idx5) = build_one(
        b"class << Object
  (def sing_orph; 1; end)..2
end
",
        &core,
    );
    assert!(!idx5.project_declares_method(None, "Object", "sing_orph"));
    assert!(!idx5.is_toplevel_def(None, "sing_orph"));
}

#[test]
fn const_path_dynamic_base_defs_file_under_span_context() {
    // Issue #188 — a `def` in the parent expression of a constant-path
    // write is still a child the reference's def walk reaches. It files
    // under the enclosing def-owner: top level here, the eval receiver in
    // an eval block, and the reopened class in a class body.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"(def dyn_const_path_top = 1; Object)::Foo = 1\n",
        &core,
    );
    assert!(idx.is_toplevel_def(None, "dyn_const_path_top"));

    let (_b, idx2) = build_one(
        b"class String\n  (def dyn_const_path_class = 1; Object)::Foo = 1\nend\n",
        &core,
    );
    assert!(idx2.project_declares_method(None, "String", "dyn_const_path_class"));

    let (_c, idx3) = build_one(
        b"String.class_eval do\n  (def dyn_const_path_eval = 1; Object)::Foo = 1\nend\n",
        &core,
    );
    assert!(idx3.project_declares_method(None, "String", "dyn_const_path_eval"));

    // Under `instance_eval` the same carrier binds on the receiver's
    // singleton, never its instance surface.
    let (_d, idx4) = build_one(
        b"String.instance_eval do\n  (def dyn_const_path_ieval = 1; Object)::Foo = 1\nend\n",
        &core,
    );
    assert!(idx4
        .singleton_methods
        .get("String")
        .is_some_and(|m| m.contains("dyn_const_path_ieval")));
    assert!(!idx4.project_declares_method(None, "String", "dyn_const_path_ieval"));

    // The compound path-write forms evaluate the same dynamic base.
    for op in ["||=", "&&=", "+="] {
        let src = format!("(def dyn_const_path_op = 1; Object)::Foo {op} 1\n");
        let (_o, idx_op) = build_one(src.as_bytes(), &core);
        assert!(
            idx_op.is_toplevel_def(None, "dyn_const_path_op"),
            "dynamic base def must file for {op}"
        );
    }

    // A class/module inside the base is a fresh owner, not the enclosing
    // one: recovering the definition-bearing node whole is what keeps its
    // `def` out of `<toplevel>`.
    let (_e, idx5) = build_one(
        b"(class HiddenConstPath; def hidden_const_path_m = 1; end; Object)::Foo = 1\n",
        &core,
    );
    assert!(!idx5.is_toplevel_def(None, "hidden_const_path_m"));
    assert!(idx5.project_declares_method(None, "HiddenConstPath", "hidden_const_path_m"));
}

#[test]
fn rooted_class_header_resets_lexical_prefix() {
    // `Source::ConstantPath.declaration_prefix` — a `::`-rooted header
    // RESETS the body's lexical prefix to the header's own name:
    // `module M; class ::Object` opens `Object` (its defs collapse to
    // bare-callable), `class ::String` reopens `String` — never
    // `M::Object` / `M::String` (review round 2, blocking 1).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M
  class ::Object
    def rooted_obj = 1
  end
end
",
        &core,
    );
    assert!(idx.is_toplevel_def(None, "rooted_obj"));
    // `::Kernel` / `::BasicObject` reset too but get NO Object collapse —
    // the reference fires on the bare call (must-still-fire control).
    let (_b, idx2) = build_one(
        b"module M
  module ::Kernel
    def rooted_kern = 1
  end
end
",
        &core,
    );
    assert!(!idx2.is_toplevel_def(None, "rooted_kern"));
    assert!(idx2.project_declares_method(None, "Kernel", "rooted_kern"));
    assert!(!idx2.project_declares_method(None, "M::Kernel", "rooted_kern"));
    // `class ::String` files under `String` — the lexical-`M::String`
    // mis-key was a pre-existing FP this also closes.
    let (_c, idx3) = build_one(
        b"module M
  class ::String
    def rooted_str = 1
  end
end
",
        &core,
    );
    assert!(idx3.project_declares_method(None, "String", "rooted_str"));
    assert!(!idx3.project_declares_method(None, "M::String", "rooted_str"));
    // Lexical control: a NON-rooted `class Object` inside `module M`
    // still names `M::Object` — the bare call keeps firing.
    let (_d, idx4) = build_one(
        b"module M
  class Object
    def lexobj = 1
  end
end
",
        &core,
    );
    assert!(!idx4.is_toplevel_def(None, "lexobj"));
    assert!(idx4.project_declares_method(None, "M::Object", "lexobj"));
    // `private` does not change the filing (the reference records the
    // running default without removing the name).
    let (_e, idx5) = build_one(
        b"module M
  class ::Object
    private
    def ro_priv = 1
  end
end
",
        &core,
    );
    assert!(idx5.is_toplevel_def(None, "ro_priv"));
}

#[test]
fn self_anchored_header_rides_rebound_self() {
    // `self_anchored_decl_prefix` — a `class self::X` header under a
    // REBOUND self names `owner::X`, not the lexical `X`: inside
    // `Object.class_eval` it records `Object::String` (so `"s".m` still
    // fires), inside `class <<` it is unnameable, and inside a plain
    // `module M` it resolves lexically (`M::String`).
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"Object.class_eval do
  class self::String
    def self_hdr = 1
  end
end
",
        &core,
    );
    assert!(idx.project_declares_method(None, "Object::String", "self_hdr"));
    assert!(!idx.project_declares_method(None, "String", "self_hdr"));
    let (_b, idx2) = build_one(
        b"class << Object
  class self::String
    def u_self = 1
  end
end
",
        &core,
    );
    // Unnameable under `class <<` — files nowhere.
    assert!(!idx2.project_declares_method(None, "Object::String", "u_self"));
    assert!(!idx2.project_declares_method(None, "String", "u_self"));
    // Lexical fallback with no rebound self: `module M` makes self `M`.
    let (_c, idx3) = build_one(
        b"module M
  class self::String
    def lex_self = 1
  end
end
",
        &core,
    );
    assert!(idx3.project_declares_method(None, "M::String", "lex_self"));
    assert!(!idx3.project_declares_method(None, "String", "lex_self"));
}

#[test]
fn rooted_header_under_singleton_cref_reanchors() {
    // `decl_nameable_under_cref?` — a `::`-rooted header escapes an
    // unnameable `class <<` cref (its name is still reachable), while a
    // bare header stays ownerless.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class << Object
  class ::String
    def rr_s = 1
  end
end
",
        &core,
    );
    assert!(idx.project_declares_method(None, "String", "rr_s"));
    let (_b, idx2) = build_one(
        b"class << Object
  class Bare
    def rr_b = 1
  end
end
",
        &core,
    );
    // A bare header below `class <<` names `#<singleton>::Bare` — nothing.
    assert!(!idx2.project_declares_method(None, "Bare", "rr_b"));
    assert!(!idx2.project_declares_method(None, "Object::Bare", "rr_b"));
}

#[test]
fn multi_segment_header_contributes_one_rung() {
    // `Source::ConstantPath.declaration_prefix` pushes the rendered name
    // as ONE prefix element, so `lexical_nesting_for_prefix` yields a
    // rung only at DECLARATION boundaries — `class ::M::N` inside
    // `module Outer` nests `M::N` alone (no bare `M` rung), and
    // `class A::B` inside `module M` nests `M::A::B`, `M` (never a
    // partial-segment `M::A` rung). Round-3: the split made `String`
    // resolve to `M::String`, a port-only `call.undefined-method`.
    let core = CoreIndex::new();
    // Rooted multi-segment header: the `M` rung must NOT exist.
    let (_a, idx) = build_one(
        b"module M
  class String
  end
end
module Outer
  class ::M::N
                  String.class_eval do
      def injected = 1
    end
  end
end
",
        &core,
    );
    assert!(idx.project_declares_method(None, "String", "injected"));
    assert!(!idx.project_declares_method(None, "M::String", "injected"));
    // Same for a `class <<` operand — resolved against the same rungs.
    let (_b, idx2) = build_one(
        b"module M
  class String
  end
end
module Outer
  class ::M::N
                  class << String
      def s_inj = 1
    end
  end
end
",
        &core,
    );
    // Singleton-side defs file nowhere on the instance side regardless —
    // assert only that the M::String instance table saw nothing.
    assert!(!idx2.project_declares_method(None, "M::String", "s_inj"));
    // Unrooted multi-segment: the enclosing `M` rung stays live (the
    // header pushes ONE `A::B` element) — `M::String` resolves — while
    // a PARTIAL segment `M::A` is never a rung: `M::A::String` declared
    // but unreachable from `class A::B`'s body.
    let (_c, idx3) = build_one(
        b"module A3
end
module M
  class String
  end
  class A3::String
  end
end
              module M
  class A3::B
    String.class_eval do
      def mid = 1
    end
  end
              class A::B
    String.class_eval do
      def via_m = 1
    end
  end
end
",
        &core,
    );
    // `class A::B` inside `module M`: rungs M::A::B, M — `M::String` wins.
    assert!(idx3.project_declares_method(None, "M::String", "via_m"));
    assert!(!idx3.project_declares_method(None, "String", "via_m"));
    // `class A3::B`: rungs M::A3::B, M — `M::String` wins over both
    // `M::A3::String` (M::A3 is NOT a rung) and `String`.
    assert!(idx3.project_declares_method(None, "M::String", "mid"));
    assert!(!idx3.project_declares_method(None, "M::A3::String", "mid"));
}

#[test]
fn def_attribution_is_per_file_macros_are_cross_file() {
    // `finalize_def_index` + `seed_discovered_methods`: a plain `def`
    // suppresses only in the file declaring it (a cross-file `def` is the
    // ADR-17 monkey-patch case `undefined-method` surfaces), while a
    // call-introduced name (`attr_reader`) survives `subtract_def_methods`
    // and suppresses cross-file.
    let core = CoreIndex::new();
    let a = lower_src(b"class String
  def xs_def; 1; end
  attr_reader :xs_attr
end
");
    let b = lower_src(b"\"s\".xs_def\n\"s\".xs_attr\n");
    let idx = SourceIndex::build_project(&[&a, &b], &core);
    // The declaring file's overlay sees both.
    assert!(idx.project_declares_method(Some(a.file_key()), "String", "xs_def"));
    assert!(idx.project_declares_method(Some(a.file_key()), "String", "xs_attr"));
    // The sibling file sees the macro but NOT the plain def.
    assert!(!idx.project_declares_method(Some(b.file_key()), "String", "xs_def"));
    assert!(idx.project_declares_method(Some(b.file_key()), "String", "xs_attr"));
    // `None` keeps the union-over-all-files answer for legacy callers.
    assert!(idx.project_declares_method(None, "String", "xs_def"));
}

#[test]
fn object_eval_def_is_per_file_only() {
    // `Object.class_eval { def m }` resolves a bare `m` ONLY in the file
    // that declares it — `source_declared_method?` reads `Object` through
    // the per-file overlay — while a toplevel `def` is project-wide
    // (`top_level_def_for`) and an `Object` macro is cross-file
    // (`subtract_def_methods` keeps it).
    let core = CoreIndex::new();
    let a = lower_src(b"Object.class_eval do
  def obj_m; 1; end
end
def top_m; 1; end
");
    let b = lower_src(b"obj_m
top_m
");
    let idx = SourceIndex::build_project(&[&a, &b], &core);
    assert!(idx.is_toplevel_def(Some(a.file_key()), "obj_m"));
    assert!(!idx.is_toplevel_def(Some(b.file_key()), "obj_m"));
    // A real toplevel `def` resolves in BOTH files.
    assert!(idx.is_toplevel_def(Some(a.file_key()), "top_m"));
    assert!(idx.is_toplevel_def(Some(b.file_key()), "top_m"));
    // An `Object` macro survives the def subtraction → cross-file.
    let c = lower_src(b"Object.class_eval do
  attr_reader :obj_attr
end
");
    let d = lower_src(b"obj_attr
");
    let idx2 = SourceIndex::build_project(&[&c, &d], &core);
    assert!(idx2.is_toplevel_def(Some(c.file_key()), "obj_attr"));
    assert!(idx2.is_toplevel_def(Some(d.file_key()), "obj_attr"));
}

#[test]
fn factory_block_def_attribution() {
    let core = CoreIndex::new();
    // `K = Class.new { def m }` — the block's def belongs to the class
    // the WRITE names, not the enclosing lexical scope and not toplevel.
    let (_a, idx) = build_one(b"K = Class.new do\n  def km; 1; end\nend\n", &core);
    assert!(!idx.is_toplevel_def(None, "km"));
    assert!(idx.project_declares_method(None, "K", "km"));
    // An anonymous factory block keeps the reference's toplevel leniency
    // (upstream #319): `Module.new { def m }` still resolves a bare call.
    let (_b, idx2) = build_one(b"Module.new do\n  def anon_m; 1; end\nend\n", &core);
    assert!(idx2.is_toplevel_def(None, "anon_m"));
}

#[test]
fn eval_block_macros_file_under_receiver() {
    // `record_call_node_methods`: `attr_reader`, `define_method`,
    // `alias_method` and the module-attr macros introduce methods under
    // the eval block's receiver — `Object` collapses them to toplevel.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class W; end\nW.class_eval do\n  attr_reader :wattr\n  define_method(:wdm) { 1 }\n  attr_accessor :wacc\n  alias_method :walias, :wattr\nend\n",
        &core,
    );
    for m in ["wattr", "wdm", "wacc", "wacc=", "walias"] {
        assert!(idx.project_declares_method(None, "W", m), "missing {m}");
        assert!(!idx.is_toplevel_def(None, m), "{m} leaked to toplevel");
    }
    let (_b, idx2) = build_one(
        b"Object.class_eval do\n  attr_reader :oattr\n  define_method(:odm) { 1 }\nend\n",
        &core,
    );
    assert!(idx2.is_toplevel_def(None, "oattr"));
    assert!(idx2.is_toplevel_def(None, "odm"));
    // A toplevel `attr_reader` records nothing (the reference declines an
    // empty prefix) — must-still-fire control.
    let (_c, idx3) = build_one(b"attr_reader :tl_attr\n", &core);
    assert!(!idx3.is_toplevel_def(None, "tl_attr"));
}

#[test]
fn class_eval_bare_and_self_receivers() {
    // A bare `class_eval` / `self.class_eval` keeps the enclosing self:
    // inside `Object.class_eval` the nested bare eval still owns Object;
    // at file toplevel the self is unnameable — defs file nowhere.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"Object.class_eval do\n  class_eval do\n    def nested_bare; 1; end\n  end\n  self.class_eval do\n    def nested_self; 1; end\n  end\nend\n",
        &core,
    );
    assert!(idx.is_toplevel_def(None, "nested_bare"));
    assert!(idx.is_toplevel_def(None, "nested_self"));
    let (_b, idx2) = build_one(
        b"class_eval do\n  def tl_eval_def; 1; end\nend\nself.class_eval do\n  def tl_self_eval_def; 1; end\nend\n",
        &core,
    );
    assert!(!idx2.is_toplevel_def(None, "tl_eval_def"));
    assert!(!idx2.is_toplevel_def(None, "tl_self_eval_def"));
}

#[test]
fn sclass_body_naming_calls_supersede_everywhere() {
    // Inside `class <<` the reference is `in_singleton_class` — a bare
    // naming call and `alias` supersede the target's slot wherever the
    // `class <<` sits: top level, nested in another class, inside an eval
    // block (`class << self` there names the eval's receiver). #490 review.
    let core = CoreIndex::new();
    for src in [
        b"module V\n  def self.x = \"s\"\nend\nclass << V\n  alias_method :x, :y\nend\n" as &[u8],
        b"module V\n  def self.x = \"s\"\nend\nclass << V\n  alias x y\nend\n" as &[u8],
        b"module V\n  def self.x = \"s\"\nend\nmodule W\n  class << V\n    attr_accessor :x\n  end\nend\n" as &[u8],
        b"module V\n  def self.x = \"s\"\nend\nV.instance_eval { class << self; alias_method :x, :y; end }\n" as &[u8],
        b"module V\n  def self.x = \"s\"\nend\nV.class_eval { class << self; alias x y; end }\n" as &[u8],
        b"module V\n  def self.x = \"s\"\nend\nV.class_eval { class << self; attr_reader :x; end }\n" as &[u8],
    ] {
        let (_a, idx) = build_one(src, &core);
        assert_eq!(
            idx.const_singleton_literal("V", "x"),
            None,
            "{}",
            String::from_utf8_lossy(src)
        );
    }
    // `class <<` inside a self-eval inside a class body still files on the
    // class — the eval does not outrank `in_singleton_class`.
    let (_b, idx2) = build_one(
        b"class V\n  def self.x = \"s\"\n  class_eval do\n    class << self\n      def x = 1\n    end\n  end\nend\n",
        &core,
    );
    assert_eq!(idx2.const_singleton_literal("V", "x"), None);
}

#[test]
fn sclass_target_def_files_on_the_sclass_owner() {
    // A def inside `class << W` inside `V.class_eval` files W's slot, not
    // the eval owner's; `class << obj` names nothing.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module V\n  def self.x = \"s\"\nend\nmodule W\n  def self.x = \"s\"\nend\nV.class_eval { class << W; def x = 1; end }\n",
        &core,
    );
    assert_eq!(idx.const_singleton_literal("W", "x"), None);
    // V's slot is NOT contested — the def filed on W.
    assert_eq!(
        idx.const_singleton_literal("V", "x"),
        Some(Scalar::Str("s".to_string()))
    );
}

// --- rigor-rs#637: the chain-walk budgets count the root entry ------------

/// `n` project modules chained `W0 include W1 …` (every one a known user:
/// an include edge or, for the last, a `def`), under the caller's prefix.
fn module_chain(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        if i + 1 < n {
            s.push_str(&format!("module W{i}; include W{}; end\n", i + 1));
        } else {
            s.push_str(&format!("module W{i}; def d; end; end\n"));
        }
    }
    s
}

#[test]
fn object_mixin_chain_limit_counts_the_owner_entry() {
    // `ResolutionChain::LIMIT` counts the chain's root entry, so a top-level
    // `include` chain of exactly CHAIN_LIMIT (100) project modules already
    // truncates and `object_mixin_may_define` must answer `true` — the
    // walk's `seen` starts holding the `<toplevel-include>` pseudo-owner.
    let core = CoreIndex::new();
    let mut src = module_chain(99);
    src.push_str("include W0\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.object_mixin_may_define(&core, "yy", true));
    assert!(!idx.object_mixin_may_define(&core, "yy", false));
    let mut src = module_chain(100);
    src.push_str("include W0\n");
    let (_b, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.object_mixin_may_define(&core, "yy", true));
    assert!(idx.object_mixin_may_define(&core, "yy", false));
}

#[test]
fn object_mixin_empty_project_module_is_declared_not_opaque() {
    // rigor-rs#665 — `Inference::ObjectMixins.declared?` counts a
    // project-declared module even when it is not `known_user` (no def, no
    // mixin edge): its surface is enumerable and EMPTY, not opaque. Only a
    // wholly undeclared include answers a bare call as opaque.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"module W1; end\ninclude W1\n", &core);
    assert!(!idx.object_mixin_may_define(&core, "yy", false));
    assert!(!idx.object_mixin_may_define(&core, "yy", true));

    let (_b, receiver_form) = build_one(b"module W0; end\nObject.include(W0)\n", &core);
    assert!(!receiver_form.object_mixin_may_define(&core, "yy", false));
    assert!(!receiver_form.object_mixin_may_define(&core, "yy", true));

    let (_c, undeclared) = build_one(b"include UnknownW\n", &core);
    assert!(undeclared.object_mixin_may_define(&core, "yy", false));
    assert!(!undeclared.object_mixin_may_define(&core, "yy", true));
}

#[test]
fn object_mixin_receiver_form_edges_are_entries_not_order_opaque() {
    // The receiver form records the same `discovered_includes` edge as an
    // in-body `include`, only unpositioned. That order mark is not an opaque
    // module: an empty target still answers known-not-to-define, while a
    // target defining the name answers for both receiver forms.
    let core = CoreIndex::new();
    let (_a, empty) = build_one(
        b"module W2; end\nmodule W1; end\nW1.include(W2)\ninclude W1\n",
        &core,
    );
    assert!(!empty.object_mixin_may_define(&core, "yy", false));
    assert!(!empty.object_mixin_may_define(&core, "yy", true));

    let (_b, defining) = build_one(
        b"module W2\n  def yy; end\nend\nmodule W1; end\nW1.include(W2)\ninclude W1\n",
        &core,
    );
    assert!(defining.object_mixin_may_define(&core, "yy", false));
    assert!(defining.object_mixin_may_define(&core, "yy", true));

    // A splat include is not a recorded constant target at all. Its order /
    // module-set marks do not make the Object-mixin union opaque (the
    // reference still fires `unresolved-toplevel` on this shape).
    let (_c, splat) = build_one(b"module W\n  include(*MODS)\nend\ninclude W\n", &core);
    assert!(!splat.object_mixin_may_define(&core, "yy", false));
    assert!(!splat.object_mixin_may_define(&core, "yy", true));
}

#[test]
fn object_mixin_chain_limit_is_one_budget_per_owner() {
    // Every file's top-level `include`s file under the ONE
    // `<toplevel-include>` owner, so two 60-module chains share its budget:
    // 1 + 120 > 100 truncates even though neither chain alone would.
    let core = CoreIndex::new();
    let mut src = String::new();
    for i in 0..60 {
        src.push_str(&format!("module A{i}; include A{}; end\n", i + 1));
    }
    src.push_str("module A60; def d; end; end\n");
    for i in 0..60 {
        src.push_str(&format!("module B{i}; include B{}; end\n", i + 1));
    }
    src.push_str("module B60; def d; end; end\ninclude A0\ninclude B0\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.object_mixin_may_define(&core, "yy", true));
}

#[test]
fn ancestor_mixin_chain_limit_counts_the_ancestor_entry() {
    // `chain_answers?`'s chain is rooted at the RBS ancestor itself, so its
    // entry counts too: `Integer.include(W0)` with 100 modules truncates.
    let core = CoreIndex::new();
    let mut src = module_chain(99);
    src.push_str("Integer.include(W0)\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.core_ancestor_may_answer(&core, "Integer", "yy"));
    let mut src = module_chain(100);
    src.push_str("Integer.include(W0)\n");
    let (_b, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.core_ancestor_may_answer(&core, "Integer", "yy"));
}

#[test]
fn instance_side_hook_def_opens_core_mixin_surface() {
    // rigor-rs#1284: `SingletonHookDecline.records_hook?` counts a hook `def`
    // on either side, so a project module mixed into a core class with an
    // instance-side `def inherited` (and the other six hooks) is hook-capable
    // and silences `5.zzz` / `Integer.zzz`.
    let core = CoreIndex::new();
    for hook in [
        "included",
        "extended",
        "prepended",
        "inherited",
        "append_features",
        "extend_object",
        "prepend_features",
    ] {
        let src = format!(
            "module Q\n  def {hook}(b); end\nend\nclass Integer\n  include Q\nend\n"
        );
        let (_a, idx) = build_one(src.as_bytes(), &core);
        assert!(
            idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance hook {hook} must open Integer's instance surface"
        );
        let ext_src = format!(
            "module Q\n  def {hook}(b); end\nend\nclass Integer\n  extend Q\nend\n"
        );
        let (_b, ext_idx) = build_one(ext_src.as_bytes(), &core);
        assert!(
            ext_idx.core_singleton_mixin_may_answer(&core, "Integer", "zzz"),
            "instance hook {hook} on an extended module must open Integer's singleton surface"
        );
    }

    // The same through prepend, receiver form, a nested module and extend
    // self, and for the singleton surface through extend.
    let (_a, prepend) = build_one(
        b"module Q\n  def inherited(b); end\nend\nclass Integer\n  prepend Q\nend\n",
        &core,
    );
    assert!(prepend.core_ancestor_may_answer(&core, "Integer", "zzz"));
    let (_b, receiver_form) = build_one(
        b"module Q\n  def inherited(b); end\nend\nInteger.include Q\n",
        &core,
    );
    assert!(receiver_form.core_ancestor_may_answer(&core, "Integer", "zzz"));
    let (_c, nested) = build_one(
        b"module Q\n  def inherited(b); end\nend\nmodule R\n  include Q\nend\nclass Integer\n  include R\nend\n",
        &core,
    );
    assert!(nested.core_ancestor_may_answer(&core, "Integer", "zzz"));
    let (_d, extend_self) = build_one(
        b"module Q\n  extend self\n  def inherited(b); end\nend\nclass Integer\n  include Q\nend\n",
        &core,
    );
    assert!(extend_self.core_ancestor_may_answer(&core, "Integer", "zzz"));
    let (_e, receiver_extend) = build_one(
        b"module Q\n  def inherited(b); end\nend\nInteger.extend Q\n",
        &core,
    );
    assert!(receiver_extend.core_singleton_mixin_may_answer(&core, "Integer", "zzz"));

    // `records_hook?`'s envelope half: a literal hook name in a class-body
    // call envelope opens the surface too.
    let (_i, macro_call) = build_one(
        b"module Q\n  define_method(:included) { |b| }\nend\nclass Integer\n  include Q\nend\n",
        &core,
    );
    assert!(macro_call.core_ancestor_may_answer(&core, "Integer", "zzz"));
    let (_j, singleton_class_macro) = build_one(
        b"module Q\n  singleton_class.define_method(:inherited) { |b| }\nend\nclass Integer\n  include Q\nend\n",
        &core,
    );
    assert!(singleton_class_macro.core_ancestor_may_answer(&core, "Integer", "zzz"));

    // Must-still-fire controls: a non-hook instance def does not open either
    // surface, and a singleton-side hook already did before this fix.
    let (_f, control) = build_one(
        b"module Q\n  def method_added(b); end\nend\nclass Integer\n  include Q\nend\n",
        &core,
    );
    assert!(!control.core_ancestor_may_answer(&core, "Integer", "zzz"));
    let (_g, control_ext) = build_one(
        b"module Q\n  def method_added(b); end\nend\nclass Integer\n  extend Q\nend\n",
        &core,
    );
    assert!(!control_ext.core_singleton_mixin_may_answer(&core, "Integer", "zzz"));
    let (_h, singleton_hook) = build_one(
        b"module Q\n  def self.inherited(b); end\nend\nclass Integer\n  include Q\nend\n",
        &core,
    );
    assert!(singleton_hook.core_ancestor_may_answer(&core, "Integer", "zzz"));
}

#[test]
fn residual_hook_evidence_forms_open_core_mixin_surface() {
    // rigor-rs#1294: every shape `SingletonHookDecline.records_hook?` reads
    // beyond an instance hook def opens a module mixed into a core class, and
    // the two coverage losses from #1291 (attr_writer, refine body) do not.
    let core = CoreIndex::new();
    let instance_rows: &[(&str, &[u8])] = &[
        (
            "def Q.included inside Q",
            b"module Q\n  def Q.included(b); end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "def Q.included at top level",
            b"module Q\nend\ndef Q.included(b); end\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.define_method(:included) inside Q",
            b"module Q\n  Q.define_method(:included) { |b| }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.define_singleton_method(:included) inside Q",
            b"module Q\n  Q.define_singleton_method(:included) { |b| }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.define_singleton_method(:included) at top level",
            b"module Q\nend\nQ.define_singleton_method(:included) { |b| }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.singleton_class.class_eval { def included }",
            b"module Q\n  Q.singleton_class.class_eval { def included(b); end }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.singleton_class.send(:define_method, :included)",
            b"module Q\n  Q.singleton_class.send(:define_method, :included) { |b| }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "alias included foo",
            b"module Q\n  def foo; end\n  alias included foo\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self; alias included foo",
            b"module Q\n  def foo; end\n  class << self\n    alias included foo\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "alias foo included",
            b"module Q\n  def foo; end\n  alias foo included\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "undef included",
            b"module Q\n  undef included\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q extends S; S includes hook module R",
            b"module R\n  def self.included(b); end\nend\nmodule S\n  include R\nend\nmodule Q\n  extend S\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q extends S; S extends R with def inherited",
            b"module R\n  def inherited(*a); end\nend\nmodule S\n  extend R\nend\nmodule Q\n  extend S\nend\nclass Integer\n  include Q\nend\n",
        ),
    ];
    for (label, src) in instance_rows {
        let (_a, idx) = build_one(src, &core);
        assert!(
            idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance surface must open for {label}"
        );
    }

    // The singleton surface's `method_missing` fold: an RBS-known core module
    // reopened with `method_missing` and extended onto a core class, and a
    // core class extending itself after defining it, both answer any name.
    let (_a, enumerable_ext) = build_one(
        b"module Enumerable\n  def method_missing(*a); end\nend\nclass Integer\n  extend Enumerable\nend\n",
        &core,
    );
    assert!(enumerable_ext.core_singleton_hook(&core, "Integer"));
    let (_b, string_self) = build_one(
        b"class String\n  def method_missing(*a); end\n  extend self\nend\n",
        &core,
    );
    assert!(string_self.core_singleton_hook(&core, "String"));
    // `include(*M)` in an extended module's body leaves its module set unknown.
    let (_c, enumerable_unnamed) = build_one(
        b"module Enumerable\n  include(*M)\nend\nclass Integer\n  extend Enumerable\nend\n",
        &core,
    );
    assert!(enumerable_unnamed.core_singleton_mixin_may_answer(&core, "Integer", "zzz"));

    // Must-still-fire controls: no hook evidence keeps both surfaces closed.
    let controls: &[(&str, &[u8])] = &[
        (
            "empty module",
            b"module Q\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "non-hook instance def",
            b"module Q\n  def method_added(b); end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "singleton_class.attr_writer only writes included=",
            b"module Q\n  singleton_class.attr_writer :included\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "hook def inside refine body is not class evidence",
            b"module Q\n  refine(Integer) { def included(b); end }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "hook def inside refine body with self",
            b"module Q\n  refine(Integer) { def self.included(b); end }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "def self.included inside class << self defines one level out",
            b"module Q\n  class << self\n    def self.included(b); end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
    ];
    for (label, src) in controls {
        let (_a, idx) = build_one(src, &core);
        assert!(
            !idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance control must keep firing: {label}"
        );
    }
    let (_d, no_extend) = build_one(
        b"class String\n  def method_missing(*a); end\nend\n",
        &core,
    );
    assert!(!no_extend.core_singleton_hook(&core, "String"));
    let (_e, include_enumerable) = build_one(
        b"module Enumerable\n  def method_missing(*a); end\nend\nclass Integer\n  include Enumerable\nend\n",
        &core,
    );
    assert!(!include_enumerable.core_singleton_hook(&core, "Integer"));
    assert!(!include_enumerable.core_singleton_mixin_may_answer(&core, "Integer", "zzz"));
    let (_f, plain_extend) = build_one(
        b"class String\n  extend self\nend\n",
        &core,
    );
    assert!(!plain_extend.core_singleton_hook(&core, "String"));
    assert!(!plain_extend.core_singleton_mixin_may_answer(&core, "String", "zzz"));
    let (_g, include_does_not_extend) = build_one(
        b"module Q\n  def inherited(b); end\nend\nclass Integer\n  include Q\nend\n",
        &core,
    );
    assert!(!include_does_not_extend.core_singleton_mixin_may_answer(&core, "Integer", "zzz"));
}

#[test]
fn residual_hook_evidence_forms_issue_1303() {
    // rigor-rs#1303: hook evidence inside a `class << self` refine DSL, an
    // `instance_eval` receiver's singleton defs/definers, a `self::`-anchored
    // `define_singleton_method`, and a `def Q.hook` in a refine DSL of an
    // anonymous class factory all open the mixin surface, as on the reference.
    let core = CoreIndex::new();
    let rows: &[(&str, &[u8])] = &[
        (
            "refine in class << self",
            b"module Q\n  class << self\n    refine(Integer) { def included(b); end }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in class << Q",
            b"module Q\n  class << Q\n    refine(Integer) { def included(b); end }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in class << self do/end",
            b"module Q\n  class << self\n    refine(Integer) do\n      def included(b); end\n    end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine define_method in class << self",
            b"module Q\n  class << self\n    refine(Integer) { define_method(:included) { |b| } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine attr_reader in class << self",
            b"module Q\n  class << self\n    refine(Integer) { attr_reader :included }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine def prepended in class << self",
            b"module Q\n  class << self\n    refine(Integer) { def prepended(b); end }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.instance_eval def included",
            b"module Q; end\nQ.instance_eval { def included(b); end }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "instance_eval def included inside Q",
            b"module Q\n  instance_eval { def included(b); end }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.instance_eval define_singleton_method",
            b"module Q; end\nQ.instance_eval { define_singleton_method(:included) { |b| } }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "instance_eval define_singleton_method inside Q",
            b"module Q\n  instance_eval { define_singleton_method(:included) { |b| } }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "self::Q.define_singleton_method inside module N",
            b"module N\n  module Q; end\n  self::Q.define_singleton_method(:included) { |b| }\nend\nclass Integer\n  include N::Q\nend\n",
        ),
        (
            "def Q.included in refine inside Class.new",
            b"module Q\n  Class.new { refine(Integer) { def Q.included(b); end } }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "def Q.included in refine inside Struct.new",
            b"module Q\n  Struct.new(:x) { refine(Integer) { def Q.included(b); end } }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "def Q.included in refine inside Data.define",
            b"module Q\n  Data.define(:x) { refine(Integer) { def Q.included(b); end } }\nend\nclass Integer\n  include Q\nend\n",
        ),
    ];
    for (label, src) in rows {
        let (_a, idx) = build_one(src, &core);
        assert!(
            idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance surface must open for {label}"
        );
    }

    // Must-still-fire controls: the same shapes without hook evidence, and
    // the nested singleton level that defines on no nameable owner.
    let controls: &[(&str, &[u8])] = &[
        (
            "receiverless def in refine inside Class.new",
            b"module Q\n  Class.new { refine(Integer) { def included(b); end } }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "def self.included in refine inside Class.new",
            b"module Q\n  Class.new { refine(Integer) { def self.included(b); end } }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "non-hook def in refine inside Class.new",
            b"module Q\n  Class.new { refine(Integer) { def Q.method_added(b); end } }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "non-hook def in class << self refine",
            b"module Q\n  class << self\n    refine(Integer) { def method_added(b); end }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "non-hook def in instance_eval",
            b"module Q; end\nQ.instance_eval { def method_added(b); end }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "self::Q.define_method is not singleton evidence",
            b"module N\n  module Q; end\n  self::Q.define_method(:included) { |b| }\nend\nclass Integer\n  include N::Q\nend\n",
        ),
        (
            "nested class << self def included",
            b"module Q\n  class << self\n    class << self\n      def included(b); end\n    end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "nested class << self alias included",
            b"module Q\n  class << self\n    class << self\n      alias included x\n    end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "nested class << self define_singleton_method",
            b"module Q\n  class << self\n    class << self\n      define_singleton_method(:included) { |b| }\n    end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
    ];
    for (label, src) in controls {
        let (_a, idx) = build_one(src, &core);
        assert!(
            !idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance control must keep firing: {label}"
        );
    }
}

#[test]
fn residual_hook_evidence_forms_issue_1315() {
    // rigor-rs#1315: `RefineSelf`'s method-body `here` (`parent.instance ==
    // CLASS`) for a `define_method` block inside a class's `class << self`,
    // `def self.x` filed on an `instance_eval` receiver, and the lenient
    // `singleton_receiver_constant_name` render for `class << self::Q` /
    // `class << foo::Q` all open the mixin surface, as on the reference.
    let core = CoreIndex::new();
    let rows: &[(&str, &[u8])] = &[
        (
            "refine in define_method inside class << self",
            b"module Q; end\nclass C\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in self.define_method inside class << self",
            b"module Q; end\nclass C\n  class << self\n    self.define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in define_method inside class_eval in class << self",
            b"module Q; end\nclass C\n  class << self\n    class_eval { define_method(:y) { refine(Integer) { def Q.included(b); end } } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine define_singleton_method in define_method inside class << self",
            b"module Q; end\nclass C\n  class << self\n    define_method(:y) { refine(Integer) { Q.define_singleton_method(:included) { |b| } } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in define_method inside Class.new class << self",
            b"module Q; end\nClass.new do\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in define_method inside Struct.new class << self",
            b"module Q; end\nStruct.new(:x) do\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in define_method inside Data.define class << self",
            b"module Q; end\nData.define(:x) do\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "refine in define_method inside nested class << self in module",
            b"module Q; end\nmodule M\n  class << self\n    class << self\n      define_method(:y) { refine(Integer) { def Q.included(b); end } }\n    end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.instance_eval def self.included",
            b"module Q; end\nQ.instance_eval { def self.included(b); end }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Q.instance_exec def self.included",
            b"module Q; end\nQ.instance_exec { def self.included(b); end }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "instance_eval def self.included inside Q",
            b"module Q\n  instance_eval { def self.included(b); end }\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self::Q def included inside module N",
            b"module Q; end\nmodule N\n  class << self::Q\n    def included(b); end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self::Q def included resolves declared N::Q",
            b"module N\n  module Q; end\n  class << self::Q\n    def included(b); end\n  end\nend\nclass Integer\n  include N::Q\nend\n",
        ),
        (
            "class << foo::Q def included inside module N",
            b"module Q; end\nmodule N\n  foo = 1\n  class << foo::Q\n    def included(b); end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << ::Q def included inside module N",
            b"module Q; end\nmodule N\n  class << ::Q\n    def included(b); end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self::Q define_singleton_method included",
            b"module Q; end\nmodule N\n  class << self::Q\n    define_singleton_method(:included) { |b| }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << foo::Q alias included",
            b"module Q; end\nmodule N\n  foo = 1\n  class << foo::Q\n    alias included x\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
    ];
    for (label, src) in rows {
        let (_a, idx) = build_one(src, &core);
        assert!(
            idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance surface must open for {label}"
        );
    }

    // The String includer in the regression shape opens String's surface too.
    let (_s, string_idx) = build_one(
        b"module Q; end\nclass C\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass String\n  include Q\nend\n",
        &core,
    );
    assert!(string_idx.core_ancestor_may_answer(&core, "String", "zzz"));

    // Must-still-fire controls: module `class << self` is NOT a class's
    // instance side, non-hook names are not evidence, and unnameable
    // receivers keep firing.
    let controls: &[(&str, &[u8])] = &[
        (
            "module class << self define_method refine",
            b"module Q; end\nmodule M\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "Module.new class << self define_method refine",
            b"module Q; end\nModule.new do\n  class << self\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self define_method non-hook def",
            b"module Q; end\nclass C\n  class << self\n    define_method(:y) { refine(Integer) { def Q.method_added(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self define_method receiverless hook def",
            b"module Q; end\nclass C\n  class << self\n    define_method(:y) { refine(Integer) { def included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << other define_method refine",
            b"module Q; end\nclass C\n  o = Object.new\n  class << o\n    define_method(:y) { refine(Integer) { def Q.included(b); end } }\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "instance_eval def self.method_added",
            b"module Q; end\nQ.instance_eval { def self.method_added(b); end }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "instance_eval def method_added",
            b"module Q; end\nQ.instance_eval { def method_added(b); end }\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << self::Q non-hook def",
            b"module Q; end\nmodule N\n  class << self::Q\n    def method_added(b); end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << foo::Q non-hook def",
            b"module Q; end\nmodule N\n  foo = 1\n  class << foo::Q\n    def method_added(b); end\n  end\nend\nclass Integer\n  include Q\nend\n",
        ),
        (
            "class << obj def included",
            b"module Q; end\no = Object.new\nclass << o\n  def included(b); end\nend\nclass Integer\n  include Q\nend\n",
        ),
    ];
    for (label, src) in controls {
        let (_a, idx) = build_one(src, &core);
        assert!(
            !idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance control must keep firing: {label}"
        );
    }
}

#[test]
fn project_sig_module_hook_evidence_issue_1324() {
    // rigor-rs#1324: a module declared only in project `sig/` has no
    // override-table row, so a hook defined on it in Ruby must still count
    // as hook evidence on the external candidate (`external_may_answer?`'s
    // `open_extend?` arm), as on the reference. A candidate with its own
    // source `def`s is a project entry on the reference chain and keeps
    // firing, as does a non-hook def and a hook on another module.
    let dir = std::env::temp_dir().join(format!("rigor-source-sig1324-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("q.rbs"), "module Q\nend\n").expect("write sig");
    let core = CoreIndex::for_project(&[], std::slice::from_ref(&dir));

    let rows: &[(&str, &[u8])] = &[
        (
            "top-level def Q.included",
            b"def Q.included(b); end\nclass Integer; include Q; end\n",
        ),
        (
            "def Q.included inside class Integer",
            b"class Integer; def Q.included(b); end; include Q; end\n",
        ),
        (
            "Q.define_singleton_method(:included)",
            b"Q.define_singleton_method(:included) { |b| }\nclass Integer; include Q; end\n",
        ),
        (
            "Q.singleton_class.class_eval def included",
            b"Q.singleton_class.class_eval { def included(b); end }\nclass Integer; include Q; end\n",
        ),
        (
            "Q.singleton_class.class_eval def self.included",
            b"Q.singleton_class.class_eval { def self.included(b); end }\nclass Integer; include Q; end\n",
        ),
        (
            "Q.singleton_class.define_method(:included)",
            b"Q.singleton_class.define_method(:included) { |b| }\nclass Integer; include Q; end\n",
        ),
    ];
    for (label, src) in rows {
        let (_a, idx) = build_one(src, &core);
        assert!(
            idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance surface must open for {label}"
        );
    }

    let controls: &[(&str, &[u8])] = &[
        ("no hook", b"class Integer; include Q; end\n"),
        (
            "non-hook def Q.foo",
            b"def Q.foo(b); end\nclass Integer; include Q; end\n",
        ),
        (
            "hook on another module",
            b"module R; end\ndef R.included(b); end\nclass Integer; include Q; end\n",
        ),
        (
            "Q.define_method(:included) is a project entry",
            b"Q.define_method(:included) { |b| }\nclass Integer; include Q; end\n",
        ),
        (
            "Q.instance_eval def self.included is a project entry",
            b"Q.instance_eval { def self.included(b); end }\nclass Integer; include Q; end\n",
        ),
        (
            "Q.instance_eval def included is a project entry",
            b"Q.instance_eval { def included(b); end }\nclass Integer; include Q; end\n",
        ),
        (
            "class << Q def included is a project entry",
            b"class << Q\n  def included(b); end\nend\nclass Integer; include Q; end\n",
        ),
        (
            "Q.class_eval def included is a project entry",
            b"Q.class_eval { def included(b); end }\nclass Integer; include Q; end\n",
        ),
    ];
    for (label, src) in controls {
        let (_a, idx) = build_one(src, &core);
        assert!(
            !idx.core_ancestor_may_answer(&core, "Integer", "zzz"),
            "instance control must keep firing: {label}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn project_sig_module_hook_evidence_singleton_issue_1324() {
    // rigor-rs#1324 review: `external_may_answer` is shared with the
    // singleton (`extend`) side. A module whose only project fact is an
    // override row (a Concern body, a foreign `def Q.extended`) is still an
    // external candidate on the reference chain and must keep its open
    // surface there too.
    let dir = std::env::temp_dir().join(format!(
        "rigor-source-sig1324-singleton-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp sig dir");
    std::fs::write(dir.join("q.rbs"), "module Q\nend\n").expect("write sig");
    let core = CoreIndex::for_project(&[], std::slice::from_ref(&dir));

    let silent: &[(&str, &[u8])] = &[
        (
            "Concern module extended onto a core class",
            b"module Q\n  extend ActiveSupport::Concern\nend\nclass Integer\n  extend Q\nend\n",
        ),
        (
            "def Q.extended with sig Q",
            b"module Q; end\ndef Q.extended(b); end\nInteger.extend(Q)\n",
        ),
    ];
    for (label, src) in silent {
        let (_a, idx) = build_one(src, &core);
        assert!(
            idx.core_singleton_mixin_may_answer(&core, "Integer", "zzz"),
            "singleton surface must open for {label}"
        );
    }

    // The no-sig row: a bundled module reopened with a hook but no project
    // `sig/` entry.
    let no_sig_core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Comparable; end\ndef Comparable.extended(b); end\nInteger.extend(Comparable)\n",
        &no_sig_core,
    );
    assert!(
        idx.core_singleton_mixin_may_answer(&no_sig_core, "Integer", "zzz"),
        "singleton surface must open for a bundled module with an extended hook"
    );

    let controls: &[(&str, &[u8])] = &[
        ("extend Q no hook", b"module Q; end\nInteger.extend(Q)\n"),
        (
            "sig-only def Q.foo on extend",
            b"def Q.foo(b); end\nInteger.extend(Q)\n",
        ),
    ];
    for (label, src) in controls {
        let (_a, idx) = build_one(src, &core);
        assert!(
            !idx.core_singleton_mixin_may_answer(&core, "Integer", "zzz"),
            "singleton control must keep firing: {label}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn singleton_mixin_chain_limit_counts_the_root_entry() {
    // `extends_answer?`'s singleton chain roots at the class object itself:
    // `Comparable`'s singleton entry plus 100 modules truncates.
    let core = CoreIndex::new();
    let mut src = module_chain(99);
    src.push_str("module Comparable; extend W0; end\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.core_singleton_mixin_may_answer(&core, "Comparable", "yy"));
    let mut src = module_chain(100);
    src.push_str("module Comparable; extend W0; end\n");
    let (_b, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.core_singleton_mixin_may_answer(&core, "Comparable", "yy"));
}

#[test]
fn singleton_self_extend_counts_the_instance_side_entry() {
    // `compute_singleton` roots the chain at the singleton entry, and a
    // self-extend inserts `instance_lin(q)` — whose head is a SECOND,
    // instance-side entry of `q` (entries intern per side, so both count in
    // `cut_position`). Budget 2 + N: 98 modules still answer nothing, 99
    // truncate (rigor-rs#667). A self-extend with no include closure stays
    // under the budget.
    let core = CoreIndex::new();
    let src = String::from("module Comparable; extend Comparable; end\n");
    let (_bare, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.core_singleton_mixin_may_answer(&core, "Comparable", "yy"));
    let mut src = module_chain(98);
    src.push_str("module Comparable; include W0; extend Comparable; end\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.core_singleton_mixin_may_answer(&core, "Comparable", "yy"));
    let mut src = module_chain(99);
    src.push_str("module Comparable; include W0; extend Comparable; end\n");
    let (_b, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.core_singleton_mixin_may_answer(&core, "Comparable", "yy"));
}

#[test]
fn singleton_self_extend_on_a_core_receiver_truncates_at_the_same_budget() {
    // The receiver-form spelling has no project declaration of `Integer`, so
    // the constant read is not shadowed and `check` reaches this consult on
    // the file: `Integer.extend(Integer)` walks `Integer`'s include closure
    // through the instance-side head, 2 + N against `cut_position`. 99
    // modules truncate; 98 still fires (the master FP was every N >= 99).
    let core = CoreIndex::new();
    let mut src = module_chain(98);
    src.push_str("Integer.include(W0)\nInteger.extend(Integer)\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.core_singleton_mixin_may_answer(&core, "Integer", "yy"));
    let mut src = module_chain(99);
    src.push_str("Integer.include(W0)\nInteger.extend(Integer)\n");
    let (_b, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.core_singleton_mixin_may_answer(&core, "Integer", "yy"));
}

#[test]
fn singleton_chain_limit_control_float_extend_head_module() {
    // Control (rigor-rs#667 acceptance): `Float.extend(E)` where `E` itself
    // includes the chain head stays a NON-self-extend row — one root entry
    // plus `E` plus the chain — so it truncates one module EARLIER than the
    // bare `extend W0` row and the fix must not move it.
    let core = CoreIndex::new();
    let mut src = module_chain(98);
    src.push_str("module E; include W0; end\nFloat.extend(E)\n");
    let (_a, idx) = build_one(src.as_bytes(), &core);
    assert!(!idx.core_singleton_mixin_may_answer(&core, "Float", "yy"));
    let mut src = module_chain(99);
    src.push_str("module E; include W0; end\nFloat.extend(E)\n");
    let (_b, idx) = build_one(src.as_bytes(), &core);
    assert!(idx.core_singleton_mixin_may_answer(&core, "Float", "yy"));
}

#[test]
fn meta_new_write_census_covers_or_path_nested_positions() {
    // rigor-rs#672 review: `discovered_classes` (`collect_class_decls`)
    // descends the whole tree and covers the or-write/path-write shapes the
    // lowering drops — `is_a?(::Foo)`-family operands consult it.
    let core = CoreIndex::new();
    let src = b"Foo ||= Struct.new(:a)\n\
                Bar ||= Class.new\n\
                module M; ::Baz = Struct.new(:a); end\n\
                module N; K::Qux = Data.define(:x); end\n\
                [1].each { Blocked = Class.new }\n\
                Mod = Struct.new(:a) if true\n\
                Ctrl = 1\n\
                Anded &&= Struct.new(:a)\n\
                k = [M].first\n\
                k::Dyn = Struct.new(:a)\n\
                module P; Orm = Module.new; end\n";
    let (_a, idx) = build_one(src, &core);
    for name in ["Foo", "Bar", "Baz", "Blocked", "Mod"] {
        assert!(idx.knows_discovered_class(name), "{name}");
    }
    assert!(idx.knows_discovered_class("N::K::Qux"));
    assert!(idx.knows_discovered_class("P::Orm"));
    // `&&=` is not a `collect_class_decls` arm; `Ctrl = 1` binds no class;
    // `k::Dyn`'s dynamic base is unnameable; `Baz` is rooted — never `M::Baz`.
    for name in ["Anded", "Ctrl", "Dyn", "M::Baz", "Qux"] {
        assert!(!idx.knows_discovered_class(name), "{name}");
    }
}

#[test]
fn meta_new_self_anchored_writes_resolve_rebound_self() {
    let core = CoreIndex::new();
    let src = b"module M; self::Foo = Struct.new(:a); end\n\
                module M2; self::Bar ||= Class.new; end\n\
                self::Top = Struct.new(:a)\n\
                module M3; self::N::Deep = Data.define(:x); end\n";
    let (_a, idx) = build_one(src, &core);
    for name in ["M::Foo", "M2::Bar", "Top", "M3::N::Deep"] {
        assert!(idx.knows_discovered_class(name), "{name}");
    }
    let src = b"class C; class << self; self::InS = Struct.new(:a); end; end\n\
                class C2; class << self; Bare = Struct.new(:a); end; end\n\
                class C3; class << self; A::Path = Struct.new(:a); end; end\n";
    let (_a, idx) = build_one(src, &core);
    assert!(!idx.knows_discovered_class("InS"));
    assert!(!idx.knows_discovered_class("Bare"));
    assert!(!idx.knows_discovered_class("C2::Bare"));
    assert!(idx.knows_discovered_class("C3::A::Path"));
}

#[test]
fn discovered_classes_records_nested_decls_and_block_self() {
    let core = CoreIndex::new();
    // `class A; class M` keys `A::M`, never bare `M` (rigor-rs#672 round 4).
    let (_a, idx) = build_one(b"class A; class M; end; end\nmodule B; module C; end; end\nclass D::E; end\n", &core);
    for name in ["A::M", "B::C", "D::E", "A", "B", "D"] {
        assert!(idx.knows_discovered_class(name), "{name}");
    }
    // `synthesize_namespace_prefixes`: `class D::E` synthesises `D`; the
    // LEAF name is never re-keyed bare (`M`/`C`/`E` stay absent).
    for name in ["M", "C", "E"] {
        assert!(!idx.knows_discovered_class(name), "{name}");
    }
    // A `Foo ||= <factory>`/`::Foo = <factory>` block's self is the write's
    // own name (`collect_meta_new_constant_decls?` covers all four write
    // shapes, not just `K =`).
    let (_a, idx) = build_one(
        b"Foo ||= Class.new do self::X = Struct.new(:a); end\n\
          M::Bar = Class.new do self::Y = Struct.new(:a); end\n\
          self::Zed = Class.new do self::Z = Struct.new(:a); end\n",
        &core,
    );
    for name in ["Foo::X", "M::Bar::Y", "Zed::Z"] {
        assert!(idx.knows_discovered_class(name), "{name}");
    }
}

/// rigor-rs#963: `BeginRescue`'s flat `body` already holds `main_body`,
/// every rescue clause's exceptions and statements, the `else` and the
/// `ensure`. A child table that also pushed the views visited each section
/// twice — ×2 per nesting level, so a few dozen nested `begin`s (or `if`/
/// `else` arms, whose `else` is a carrier with `main_body == body`) never
/// finished. Every child table must list each child once.
#[test]
fn child_tables_list_each_begin_rescue_child_once() {
    let ast = lower_src(
        b"begin\n  a = 1\n  begin; b; rescue ArgumentError => e; c; ensure; d; end\n\
          rescue TypeError, NameError\n  f\nelse\n  g\nensure\n  h\nend\n\
          if x\n  1\nelse\n  y; z\nend\n\
          case q\nin Integer then r; s\nend\n\
          (t; u)\n",
    );
    let mut begins = 0;
    for (_, node) in ast.iter() {
        if matches!(node, rigor_parse::Node::BeginRescue { .. }) {
            begins += 1;
        }
        for (table, kids) in [
            ("refine_walk::child_ids", {
                let mut v = Vec::new();
                super::refine_walk::child_ids(node, &mut v);
                v
            }),
            ("def_attribution::def_walk_children", {
                let mut v = Vec::new();
                super::def_attribution::def_walk_children(node, &mut v);
                v
            }),
            ("flow_writes::node_child_ids", {
                let mut v = Vec::new();
                crate::flow_writes::node_child_ids(node, &mut v);
                v
            }),
        ] {
            let unique: std::collections::HashSet<_> = kids.iter().collect();
            assert_eq!(unique.len(), kids.len(), "{table} repeats a child of {node:?}");
        }
    }
    // The real `begin`s, the `else` carrier, the `in` carrier, the parens.
    assert!(begins >= 5, "expected the BeginRescue shapes, saw {begins}");
}

// --- rigor-rs#905 — the constants-flavor resolution chain ----------------

/// The scope names `constant_scope_worlds` answers in chain order, or the
/// master (BFS) list when the chain cannot settle.
fn worlds(idx: &SourceIndex, class: &str) -> (Vec<String>, Option<Vec<String>>, bool) {
    match idx.constant_scope_worlds(class) {
        ConstantScopeWorlds::Settled { scopes, retro } => (scopes, retro, false),
        ConstantScopeWorlds::Master(scopes) => (scopes, None, true),
    }
}

#[test]
fn constant_scopes_includes_latest_statement_nearest() {
    // `include M; include Q` ⇒ [Q, M]: Ruby puts the LAST include nearest.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule Q; end\nclass Sub\n  include M\n  include Q\nend\n",
        &core,
    );
    let (scopes, retro, master) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["Q".to_string(), "M".to_string()]);
    assert!(retro.is_none());
    assert!(!master);
}

#[test]
fn constant_scopes_prepend_region_ahead_of_includes() {
    // `include M; prepend Q` ⇒ [Q, M]: the prepend region sits ahead of the
    // class's includes even when its statement is written later.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule Q; end\nclass Sub\n  include M\n  prepend Q\nend\n",
        &core,
    );
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["Q".to_string(), "M".to_string()]);
}

#[test]
fn constant_scopes_include_group_keeps_argument_order() {
    // `include M, Q` ⇒ [M, Q]: one group's arguments land as a unit, first
    // argument nearest.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule Q; end\nclass Sub\n  include M, Q\nend\n",
        &core,
    );
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["M".to_string(), "Q".to_string()]);
}

#[test]
fn constant_scopes_two_prepends_latest_nearest() {
    // `prepend P1; prepend P2` ⇒ [P2, P1]: each prepend lands ahead of the
    // earlier one.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module P1; end\nmodule P2; end\nclass Sub\n  prepend P1\n  prepend P2\nend\n",
        &core,
    );
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["P2".to_string(), "P1".to_string()]);
}

#[test]
fn constant_scopes_depth_first_before_superclass() {
    // `class Sub < Base; include A` with A including M ⇒ [A, M, Base]: the
    // included module's own chain expands depth-first BEFORE the superclass.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule A\n  include M\nend\nclass Base; end\nclass Sub < Base\n  include A\nend\n",
        &core,
    );
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["A".to_string(), "M".to_string(), "Base".to_string()]);
}

#[test]
fn constant_scopes_declared_class_wins_over_written_constant() {
    // `class Base; Base = 1` — the resolver's `project?` is blind to writes:
    // `Sub < Base` consults `Base` (the declared class), not nothing.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class Base; end\nBase = 1\nclass Sub < Base\nend\n",
        &core,
    );
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["Base".to_string()]);
}

#[test]
fn constant_scopes_written_only_spelling_yields_nothing() {
    // `Base = 1` with NO declaration: the spelling binds a written constant,
    // contributes no scope — `Sub`'s ancestor rung is empty.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"Base = 1\nclass Sub < Base\nend\n", &core);
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert!(scopes.is_empty());
}

#[test]
fn constant_scopes_include_skip_fork_carries_retro() {
    // `class C < B; include M` where B already includes M: Ruby skips the
    // include (the module is already on the chain) — the port's one
    // settle-able fork, so the retro world rides along.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nclass B\n  include M\nend\nclass C < B\n  include M\nend\n",
        &core,
    );
    let (scopes, retro, master) = worlds(&idx, "C");
    assert!(!master);
    assert!(retro.is_some());
    // Chain world: the forked M lands at its include position; retro drops
    // it and M stays at its superclass position.
    assert_eq!(scopes, vec!["M".to_string(), "B".to_string()]);
    assert_eq!(retro.unwrap(), vec!["B".to_string(), "M".to_string()]);
}

#[test]
fn constant_scopes_master_order_is_nearest_first() {
    // Master's BFS reads `discovered_includes` — NEAREST-FIRST (the
    // unshift order), not written order: `include N; include M` queues M
    // before N.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule N; end\nclass Sub\n  include N\n  include M\nend\n",
        &core,
    );
    assert_eq!(
        idx.master_constant_scopes("Sub"),
        vec!["M".to_string(), "N".to_string()]
    );
}

#[test]
fn constant_scopes_master_after_order_mark() {
    // An unpositioned mixin edge (a conditional `include`) marks the class:
    // the chain cannot settle, so the worlds answer master's order.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule Q; end\nclass Sub\n  include M\n  if $x\n    include W\n  end\n  include Q\nend\n",
        &core,
    );
    let (scopes, _, master) = worlds(&idx, "Sub");
    assert!(master);
    assert_eq!(scopes, vec!["Q".to_string(), "M".to_string()]);
}

#[test]
fn constant_scopes_module_ancestors() {
    // Modules mix in too: `module Sub; include M` consults M.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule Sub\n  include M\nend\n",
        &core,
    );
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["M".to_string()]);
}

#[test]
fn constant_scopes_rooted_superclass() {
    // `class Sub < ::Base` resolves the rooted name at the top level.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class Base; end\nclass Sub < ::Base\nend\n", &core);
    let (scopes, _, _) = worlds(&idx, "Sub");
    assert_eq!(scopes, vec!["Base".to_string()]);
}

#[test]
fn constant_scopes_prepend_region_duplicate_masters() {
    // #941 review: `prepend P; include A` where A's chain and P's chain both
    // carry M — the include-side duplicate sits inside the PREPEND region
    // (`found < origin`), a fork the retro world cannot repeat ⇒ master,
    // never a settled chain.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule A\n  include M\nend\nmodule P\n  include M\nend\nclass C\n  prepend P\n  include A\nend\n",
        &core,
    );
    let (scopes, retro, master) = worlds(&idx, "C");
    assert!(master);
    assert!(retro.is_none());
    // Master's order: the prepend P is nearest, then A, then M.
    assert_eq!(
        scopes,
        vec!["P".to_string(), "A".to_string(), "M".to_string()]
    );
}

#[test]
fn constant_scopes_master_carries_unpositioned_edges_in_write_order() {
    // #941 review: `discovered_includes` holds EVERY recorded edge — the
    // conditional `include W` (unpositioned) interleaves with the direct
    // `include M` by write order, so master's list is [W, M], not [M].
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nmodule W; end\nclass Sub\n  include M\n  if $x\n    include W\n  end\nend\n",
        &core,
    );
    let (scopes, _, master) = worlds(&idx, "Sub");
    assert!(master);
    assert_eq!(scopes, vec!["W".to_string(), "M".to_string()]);
}

#[test]
fn constant_scopes_master_carries_receiver_form_edges() {
    // `C.include(M)` outside the body records the same edge the
    // declaration form does — master's BFS consults it.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"module M; end\nSub.include(M)\nclass Sub; end\n", &core);
    assert_eq!(idx.master_constant_scopes("Sub"), vec!["M".to_string()]);
}

#[test]
fn constant_scopes_master_unpositioned_repeated_target_keeps_first_position() {
    // `include M; if $x; include M; end` — the unpositioned repeat of M
    // keeps its earlier position: the list is still [M].
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module M; end\nclass Sub\n  include M\n  if $x\n    include M\n  end\nend\n",
        &core,
    );
    assert_eq!(idx.master_constant_scopes("Sub"), vec!["M".to_string()]);
}

// --- rigor-rs#202: explicit-receiver literal returns ----------------------

#[test]
fn instance_literal_return_pins_the_literal_tail() {
    // `Foo.new.bar` over `def bar = 1` answers `1`, not `Integer`: the
    // reference types the body. The nominal tier-4b entry stays as the
    // fallback for tails the fold cannot pin.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class Foo\n  def bar = 1\n  def s = \"x\".upcase\nend\n", &core);
    assert_eq!(idx.instance_literal_return("Foo", "bar"), Some(Scalar::Int(1)));
    assert_eq!(idx.instance_literal_return("Foo", "s"), Some(Scalar::Str("X".into())));
    assert_eq!(idx.method_return("Foo", "bar"), Some("Integer"));
    assert!(!idx.instance_return_overridden("Foo", "bar"));
}

#[test]
fn overridden_instance_return_is_flagged_and_unpinned() {
    // A related subclass redefines `bar`: the reference degrades the
    // pinned return to `Dynamic[top]` (`degrade_if_overridable`), so the
    // key carries no literal and is flagged for the call site to decline.
    // An unrelated same-name class is not an override.
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class Foo\n  def bar = 1\nend\nclass Sub < Foo\n  def bar = 2\nend\nclass Other\n  def bar = 3\nend\n",
        &core,
    );
    assert_eq!(idx.instance_literal_return("Foo", "bar"), None);
    assert!(idx.instance_return_overridden("Foo", "bar"));
    assert_eq!(idx.instance_literal_return("Other", "bar"), Some(Scalar::Int(3)));
    assert!(!idx.instance_return_overridden("Other", "bar"));
}

#[test]
fn instance_def_params_record_each_site() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class Foo\n  def bar(x, k: 1) = 1\nend\n", &core);
    let params = idx.instance_def_params("Foo", "bar");
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].required, 1);
    assert_eq!(params[0].keywords.len(), 1);
    assert!(idx.instance_def_params("Foo", "nope").is_empty());
}

// --- K5 (#1185): recorded-nesting ladder ---------------------------------

fn recorded(chain: &[&str]) -> crate::const_resolver::Nesting {
    crate::const_resolver::Nesting::Recorded(chain.iter().map(|s| (*s).to_string()).collect())
}

#[test]
fn k5_ladder_rooted_read_asks_the_top_level_alone() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class A::B\n  K = 9\nend\n", &core);
    let nesting = recorded(&["A::B", "A"]);
    assert_eq!(idx.resolve_ladder_name("K", &nesting, Some("A::B"), true), None);
    let (_b, idx) = build_one(b"K = 5\nclass A::B\n  K = 9\nend\n", &core);
    assert_eq!(
        idx.resolve_ladder_name("K", &nesting, Some("A::B"), true).as_deref(),
        Some("K")
    );
}

#[test]
fn k5_ladder_relative_path_joins_rung_and_name() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(b"class A::B\n  K = 9\nend\nmodule A\n  B::K\nend\n", &core);
    let nesting = recorded(&["A"]);
    assert_eq!(
        idx.resolve_ladder_name("B::K", &nesting, Some("A"), false).as_deref(),
        Some("A::B::K")
    );
}

#[test]
fn k5_ladder_rooted_body_reads_rooted_then_outer() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"K = 1\nmodule Outer\n  class ::Rooted\n    K = \"s\"\n  end\nend\n",
        &core,
    );
    let nesting = recorded(&["Rooted", "Outer"]);
    assert_eq!(
        idx.resolve_ladder_name("K", &nesting, Some("Rooted"), false).as_deref(),
        Some("Rooted::K")
    );
}

#[test]
fn k5_ladder_keeps_the_outer_rung() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"X = 1\nmodule Outer\n  X = \"s\"\n  class ::Rooted\n  end\nend\n",
        &core,
    );
    let nesting = recorded(&["Rooted", "Outer"]);
    assert_eq!(
        idx.resolve_ladder_name("X", &nesting, Some("Rooted"), false).as_deref(),
        Some("Outer::X")
    );
}

#[test]
fn k5_ladder_compact_write_answers_a_deep_read() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"class M::N\n  Array = 1\nend\n",
        &core,
    );
    let nesting = recorded(&["M::N", "M"]);
    assert_eq!(
        idx.resolve_ladder_name("Array", &nesting, Some("M::N"), false).as_deref(),
        Some("M::N::Array")
    );
}

#[test]
fn k5_ladder_nested_string_under_rooted_header() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Outer\n  class ::Rooted\n    class String\n      def zz = 1\n      end\n    end\nend\n",
        &core,
    );
    assert!(
        idx.knows_discovered_decl("Rooted::String"),
        "expected Rooted::String in discovered_decls"
    );
    let nesting = recorded(&["Rooted", "Outer"]);
    assert_eq!(
        idx.resolve_ladder_name("String", &nesting, Some("Rooted"), false).as_deref(),
        Some("Rooted::String")
    );
}


#[test]
fn mixin_constant_arguments_expand_the_override_includes_table() {
    let core = CoreIndex::new();
    let (_a, idx) = build_one(
        b"module Helper; def help = 1; end\nclass Inc\n  HELPER = Helper\n  include HELPER\n  def m = help.upcase\nend\n",
        &core,
    );
    assert_eq!(
        idx.override_classes.get("Inc").unwrap().includes,
        vec!["Helper".to_string()]
    );
    assert_eq!(idx.override_ancestor_names("Inc"), vec!["Helper".to_string()]);
    assert!(!idx.unnamed_mixin_on_chain("Inc"));
}

#[test]
fn mixin_constant_arguments_guard_declines_a_nested_first_segment() {
    let core = CoreIndex::new();
    let a = lower_src(
        b"module Helper; def help = 1; end\nclass Inc\n  HELPER = Helper\n  include HELPER\n  def m = help.upcase\nend\n",
    );
    let top = lower_src(b"module Helper2; end\n");
    let nested = lower_src(b"module Inc; class Helper; end; end\n");
    let nested_write = lower_src(b"module Other; Helper = 1; end\n");

    let ok = SourceIndex::build_project(&[&a, &top], &core);
    assert!(!ok.unnamed_mixin_on_chain("Inc"));
    assert_eq!(ok.override_ancestor_names("Inc"), vec!["Helper".to_string()]);

    let guarded = SourceIndex::build_project(&[&a, &nested], &core);
    assert!(guarded.unnamed_mixin_on_chain("Inc"));

    let guarded_write = SourceIndex::build_project(&[&a, &nested_write], &core);
    assert!(guarded_write.unnamed_mixin_on_chain("Inc"));

    // Upstream #3698's review — the reference names `self::X = …` through
    // the rebound self (`Foo.class_eval { … }` → `Foo::X`, meta-new blocks →
    // `K::X`, `define_method` / dynamic receiver → `*::X`); every nested
    // shape guards the bound root, while the top-level, `Object.class_eval`
    // and `class << self` keys stay bare and leave the rewrite live.
    for (label, src) in [
        ("class_eval", b"class Foo; end\nFoo.class_eval { self::Helper = 1 }\n".as_slice()),
        ("module_eval", b"class Foo; end\nFoo.module_eval { self::Helper = 1 }\n".as_slice()),
        ("class_exec", b"class Foo; end\nFoo.class_exec { self::Helper = 1 }\n".as_slice()),
        ("module_exec", b"class Foo; end\nFoo.module_exec { self::Helper = 1 }\n".as_slice()),
        ("instance_eval", b"class Foo; end\nFoo.instance_eval { self::Helper = 1 }\n".as_slice()),
        ("instance_exec", b"class Foo; end\nFoo.instance_exec { self::Helper = 1 }\n".as_slice()),
        ("meta-new Class", b"K = Class.new { self::Helper = 1 }\n".as_slice()),
        ("meta-new Module", b"K = Module.new { self::Helper = 1 }\n".as_slice()),
        ("meta-new Struct", b"K = Struct.new(:x) { self::Helper = 1 }\n".as_slice()),
        ("meta-new freeze", b"K = Class.new { self::Helper = 1 }.freeze\n".as_slice()),
        ("or-write meta-new", b"K ||= Class.new { self::Helper = 1 }\n".as_slice()),
        ("define_method", b"define_method(:x) { self::Helper = 1 }\n".as_slice()),
        ("dynamic eval", b"foo = Object.new\nfoo.class_eval { self::Helper = 1 }\n".as_slice()),
    ] {
        let b = lower_src(src);
        let idx = SourceIndex::build_project(&[&a, &b], &core);
        assert!(idx.unnamed_mixin_on_chain("Inc"), "{label} must guard");
    }
    for (label, src) in [
        ("top-level self::", b"self::Helper = 1\n".as_slice()),
        ("Object.class_eval", b"Object.class_eval { self::Helper = 1 }\n".as_slice()),
        (
            "class << self",
            b"class Foo; class << self; self::Helper = 1; end; end\n".as_slice(),
        ),
        (
            "bare meta-new under class << self",
            b"class << self\n  K = Class.new { self::Helper = 1 }\nend\n".as_slice(),
        ),
        (
            "self:: under class << self",
            b"class << self\n  self::Helper = 1\nend\n".as_slice(),
        ),
        (
            "self::A:: under class << self",
            b"class << self\n  self::A::Helper = 1\nend\n".as_slice(),
        ),
    ] {
        let b = lower_src(src);
        let idx = SourceIndex::build_project(&[&a, &b], &core);
        assert!(!idx.unnamed_mixin_on_chain("Inc"), "{label} must stay live");
    }

    // Round-2 review X family: a NAMED rebound self inside `class << self`
    // still names a nested key (`Foo::Helper` / `K::Helper`), while an
    // opaque bare meta-new stays un-nested.
    for (label, src) in [
        (
            "class_eval in singleton body",
            b"class Foo; end\nclass << self\n  Foo.class_eval { self::Helper = 1 }\nend\n"
                .as_slice(),
        ),
        (
            "multi-segment tail in singleton body",
            b"class Foo; end\nclass << self\n  Foo.class_eval { self::A::Helper = 1 }\nend\n"
                .as_slice(),
        ),
        (
            "rooted meta-new path in singleton body",
            b"class << self\n  ::K = Class.new { self::Helper = 1 }\nend\n".as_slice(),
        ),
        (
            "constant meta-new path in singleton body",
            b"class << self\n  C::K = Class.new { self::Helper = 1 }\nend\n".as_slice(),
        ),
        (
            "or-write in singleton class_eval",
            b"class Foo; end\nclass << self\n  Foo.class_eval { self::Helper ||= 1 }\nend\n"
                .as_slice(),
        ),
        (
            "instance_eval in singleton body",
            b"class Foo; end\nclass << self\n  Foo.instance_eval { self::Helper = 1 }\nend\n"
                .as_slice(),
        ),
        (
            "frozen rooted meta-new in singleton body",
            b"class << self\n  ::K = Class.new { self::Helper = 1 }.freeze\nend\n".as_slice(),
        ),
        (
            "nested class_eval in singleton body",
            b"class Foo; end\nclass << self\n  Foo.class_eval { self::Bar.class_eval { self::Helper = 1 } }\nend\n"
                .as_slice(),
        ),
    ] {
        let b = lower_src(src);
        let idx = SourceIndex::build_project(&[&a, &b], &core);
        assert!(idx.unnamed_mixin_on_chain("Inc"), "{label} must guard");
    }

    // Receiver-form include/prepend owners enter the reference's
    // `class_sources` (`includes.keys`), so a bound root matching their last
    // segment guards the rewrite; `extend` is not an include owner.
    let root_b = lower_src(
        b"module B; def help = 1; end\nclass Inc\n  H = B\n  include H\n  def m = help.upcase\nend\n",
    );
    for (label, src) in [
        ("receiver include", b"module M; end\nA::B.include(M)\n".as_slice()),
        ("receiver prepend", b"module M; end\nA::B.prepend(M)\n".as_slice()),
        (
            "receiver send include",
            b"module M; end\nA::B.send(:include, M)\n".as_slice(),
        ),
        (
            "receiver send prepend",
            b"module M; end\nA::B.send(:prepend, M)\n".as_slice(),
        ),
        (
            "receiver class_eval include",
            b"module M; end\nclass A; end\nA::B.class_eval { include M }\n".as_slice(),
        ),
    ] {
        let b = lower_src(src);
        let idx = SourceIndex::build_project(&[&root_b, &b], &core);
        assert!(idx.unnamed_mixin_on_chain("Inc"), "{label} must guard");
    }
    let receiver_extend = lower_src(b"module M; end\nA::B.extend(M)\n");
    let idx = SourceIndex::build_project(&[&root_b, &receiver_extend], &core);
    assert!(!idx.unnamed_mixin_on_chain("Inc"), "extend is not an include owner");
}
