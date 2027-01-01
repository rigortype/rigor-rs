use super::*;
use imbl::{hashmap, hashset, vector};
use rigor_types::ShapeMember;

fn fields_mut(scope: &mut Scope) -> &mut ScopeFields {
    Rc::make_mut(&mut scope.fields)
}


fn edges(types: &Interner) -> (Scope, Scope) {
    let left = Scope::new(types);
    (left.clone(), left)
}

// scope.rb:2646,2798 — intersection of keys, union of types for all four tables.
#[test]
fn joins_shared_bindings_without_adding_one_sided_names() {
    let mut t = Interner::new();
    let (one, two) = (t.int(1), t.int(2));
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).locals = hashmap!["x".into() => one, "left".into() => one];
    fields_mut(&mut r).locals = hashmap!["x".into() => two, "right".into() => two];
    fields_mut(&mut l).ivars = hashmap!["@x".into() => one, "@left".into() => one];
    fields_mut(&mut r).ivars = hashmap!["@x".into() => two];
    fields_mut(&mut l).cvars = hashmap!["@@x".into() => one];
    fields_mut(&mut r).cvars = hashmap!["@@x".into() => two, "@@right".into() => two];
    fields_mut(&mut l).globals = hashmap!["$x".into() => one, "$left".into() => one];
    fields_mut(&mut r).globals = hashmap!["$x".into() => two];
    let j = l.join(&r, &mut t).fields;
    let expected = Algebra::union(&mut t, &[one, two]);
    assert_eq!(j.locals, hashmap!["x".into() => expected]);
    assert_eq!(j.ivars, hashmap!["@x".into() => expected]);
    assert_eq!(j.cvars, hashmap!["@@x".into() => expected]);
    assert_eq!(j.globals, hashmap!["$x".into() => expected]);
    assert_eq!(l.fields.locals["x"], one);
    assert_eq!(r.fields.locals["x"], two);
}

// scope.rb:2646 — different environments (here file-local interner IDs) cannot be joined.
#[test]
#[should_panic(expected = "same evaluation unit")]
fn rejects_a_scope_from_another_interner() {
    let mut t = Interner::new();
    Scope::new(&t).join(&Scope::new(&Interner::new()), &mut t);
}

// scope.rb:2684 — `$_` alone unbinds when branches bind it differently.
#[test]
fn unbinds_split_last_line() {
    let mut t = Interner::new();
    let (one, nil) = (t.int(1), t.nil());
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).globals = hashmap!["$_".into() => one, "$1".into() => one];
    fields_mut(&mut r).globals = hashmap!["$_".into() => nil, "$1".into() => nil];
    let j = l.join(&r, &mut t).fields;
    assert!(!j.globals.contains_key("$_"));
    assert_eq!(j.globals["$1"], Algebra::union(&mut t, &[one, nil]));
    fields_mut(&mut r).globals.insert("$_".into(), one);
    assert_eq!(l.join(&r, &mut t).fields.globals["$_"], one);
}

// combinator.rb:433,838 — flatten and normalise without spreading Dynamic.
#[test]
fn binding_union_keeps_dynamic_and_static_as_distinct_members() {
    let mut t = Interner::new();
    let (a, b, top, bot) = (t.int(1), t.int(2), t.top(), t.bottom());
    let untyped = t.untyped();
    let dyn_a = t.intern(Type::Dynamic(a));
    let ab = Algebra::union(&mut t, &[a, b]);
    let members = Algebra::union(&mut t, &[a, b, untyped]);
    let dynamics = Algebra::union(&mut t, &[untyped, dyn_a]);
    assert_eq!(union(&mut t, ab, untyped), members);
    assert_eq!(union(&mut t, untyped, dyn_a), dynamics);
    assert_eq!(union(&mut t, ab, a), ab);
    assert_eq!(union(&mut t, ab, bot), ab);
    assert_eq!(union(&mut t, ab, top), top);
}

// combinator.rb:945–1089 — contained tuples/shapes collapse, but not a
// different spine or a value-pinned member beside its nominal class.
#[test]
fn binding_union_absorbs_only_contained_shapes() {
    let mut t = Interner::new();
    let (a, b) = (t.int(1), t.int(2));
    let ab = Algebra::union(&mut t, &[a, b]);
    let tuple_a = t.intern(Type::Tuple(vec![a]));
    let tuple_ab = t.intern(Type::Tuple(vec![ab]));
    let longer = t.intern(Type::Tuple(vec![a, b]));
    let hash = |t: &mut Interner, value, optional| {
        t.intern(Type::HashShape(vec![ShapeMember {
            key: rigor_types::ShapeKey::Sym("x".into()),
            value,
            optional,
        }], false))
    };
    let hash_a = hash(&mut t, a, false);
    let hash_ab = hash(&mut t, ab, false);
    let hash_opt = hash(&mut t, ab, true);
    assert_eq!(union(&mut t, tuple_a, tuple_ab), tuple_ab);
    assert_eq!(union(&mut t, hash_a, hash_ab), hash_ab);
    assert_eq!(
        union(&mut t, longer, tuple_ab),
        Algebra::union(&mut t, &[longer, tuple_ab])
    );
    assert_eq!(
        union(&mut t, hash_a, hash_opt),
        Algebra::union(&mut t, &[hash_a, hash_opt])
    );
}

// statement_evaluator.rb:9755 — left/right half-bound locals survive with nil;
// ordinary Scope#join semantics still apply to sigilled variables.
#[test]
fn injects_nil_into_locals_only() {
    let mut t = Interner::new();
    let (a, b, nil) = (t.int(1), t.int(2), t.nil());
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).locals = hashmap!["both".into() => a, "left".into() => a];
    fields_mut(&mut l).ivars = hashmap!["@l".into() => a];
    fields_mut(&mut l).cvars = hashmap!["@@l".into() => a];
    fields_mut(&mut r).locals = hashmap!["both".into() => b, "right".into() => b];
    fields_mut(&mut r).globals = hashmap!["$r".into() => b];
    let j = l.join_with_nil_injection(&r, &mut t).fields;
    assert_eq!(
        j.locals,
        hashmap![
            "left".into() => Algebra::union(&mut t, &[a, nil]),
            "right".into() => Algebra::union(&mut t, &[b, nil]),
            "both".into() => Algebra::union(&mut t, &[a, b]),
        ]
    );
    assert!(j.ivars.is_empty() && j.cvars.is_empty() && j.globals.is_empty());
}

fn eq_fact(name: &str, ty: TypeId) -> Rc<Fact> {
    Rc::new(Fact {
        bucket: FactBucket::Relational,
        targets: vector![FactTarget::Variable(Var::Local(name.into()))],
        predicate: "==".into(),
        payload: Some(FactPayload::Type(ty)),
        positive: true,
        stability: "local_binding".into(),
    })
}

// scope.rb:2819 and fact_store.rb:113 — retain the receiver's order and only
// structural matches (not every fact about a matching target).
#[test]
fn joins_matching_facts_in_left_order() {
    let mut t = Interner::new();
    let (a, b) = (t.int(1), t.int(2));
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).fact_store = vector![eq_fact("x", a), eq_fact("y", b), eq_fact("z", a)];
    fields_mut(&mut r).fact_store = vector![eq_fact("y", b), eq_fact("x", a), eq_fact("z", b)];
    assert_eq!(
        l.join(&r, &mut t).fields.fact_store,
        vector![eq_fact("x", a), eq_fact("y", b)]
    );
}

// scope.rb:2820 — TypeId equality in the owning interner; no union here.
#[test]
fn keeps_self_type_only_on_agreement() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).self_type = Some(t.int(1));
    fields_mut(&mut r).self_type = Some(t.int(1));
    assert_eq!(l.join(&r, &mut t).fields.self_type, l.fields.self_type);
    fields_mut(&mut r).self_type = Some(t.int(2));
    assert_eq!(l.join(&r, &mut t).fields.self_type, None);
}

fn index(receiver: &str, key: &str) -> IndexedKey {
    IndexedKey {
        receiver: Var::Local(receiver.into()),
        index: Index::Literal(Rc::new(Scalar::Sym(key.into()))),
    }
}

fn chain(receiver: &str, method: &str) -> ChainKey {
    ChainKey {
        receiver: Var::Local(receiver.into()),
        method: method.into(),
    }
}

// scope.rb:2825 — both edges must narrow the same indexed address.
#[test]
fn joins_shared_indexed_narrowings() {
    let mut t = Interner::new();
    let (a, b) = (t.int(1), t.int(2));
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).indexed_narrowings = hashmap![index("h", "k") => a, index("h", "l") => a];
    fields_mut(&mut r).indexed_narrowings = hashmap![index("h", "k") => b, index("h", "r") => b];
    assert_eq!(
        l.join(&r, &mut t).fields.indexed_narrowings,
        hashmap![index("h", "k") => Algebra::union(&mut t, &[a, b])]
    );
}

// scope.rb:2826 — chain narrowing survival likewise depends on the whole key.
#[test]
fn joins_shared_method_chain_narrowings() {
    let mut t = Interner::new();
    let (a, b) = (t.int(1), t.int(2));
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).method_chain_narrowings = hashmap![chain("a", "first") => a, chain("b", "first") => a];
    fields_mut(&mut r).method_chain_narrowings = hashmap![chain("a", "first") => b, chain("a", "last") => b];
    assert_eq!(
        l.join(&r, &mut t).fields.method_chain_narrowings,
        hashmap![chain("a", "first") => Algebra::union(&mut t, &[a, b])]
    );
}

// scope.rb:3028–3066 — intersect ordinary marks, union taint, join copy pairs
// with both-arm backing and drop a one-sided copy's sourced-local mark.
#[test]
fn joins_declaration_marks_by_kind() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    let local = |name: &str| Var::Local(name.into());
    fields_mut(&mut l).declaration_sourced = DeclarationMarks {
        sourced: hashset![
            local("x"),
            local("left"),
            local("one_copy"),
            local("two_copies"),
            local("right_copy")
        ],
        gradual_narrowings: hashset!["x".into(), "left".into()],
        inferred_params: hashset!["left".into()],
        global_copies: hashmap!["one_copy".into() => vector!["$l".into()], "two_copies".into() => vector!["$l".into()]],
    };
    fields_mut(&mut r).declaration_sourced = DeclarationMarks {
        sourced: hashset![
            local("x"),
            local("one_copy"),
            local("two_copies"),
            local("right_copy")
        ],
        gradual_narrowings: hashset!["x".into(), "right".into()],
        inferred_params: hashset!["right".into()],
        global_copies: hashmap!["right_copy".into() => vector!["$r".into()], "two_copies".into() => vector!["$r".into(), "$l".into()]],
    };
    let j = l.join(&r, &mut t).fields.declaration_sourced.clone();
    assert_eq!(j.sourced, hashset![local("x"), local("two_copies")]);
    assert_eq!(j.gradual_narrowings, hashset!["x".into()]);
    assert_eq!(j.inferred_params, hashset!["left".into(), "right".into()]);
    assert_eq!(
        j.global_copies,
        hashmap!["two_copies".into() => vector!["$l".into(), "$r".into()]]
    );
}

// scope.rb:3115 — either branch's published-constant mark withholds a firing.
#[test]
fn unions_published_constant_marks() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    let a = Var::Local("x".into());
    let b = Var::Ivar("@x".into());
    fields_mut(&mut l).published_constant_sourced = hashset![a.clone()];
    fields_mut(&mut r).published_constant_sourced = hashset![b.clone()];
    assert_eq!(
        l.join(&r, &mut t).fields.published_constant_sourced,
        hashset![a, b]
    );
}

// scope.rb:2950 — intersect the fold grant; sharing the original map is OK.
#[test]
fn intersects_struct_fold_safety() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).struct_fold_safe_locals = hashset!["s".into(), "left".into()];
    fields_mut(&mut r).struct_fold_safe_locals = hashset!["s".into(), "right".into()];
    assert_eq!(
        l.join(&r, &mut t).fields.struct_fold_safe_locals,
        hashset!["s".into()]
    );
    assert!(
        l.join(&l.clone(), &mut t)
            .fields
            .struct_fold_safe_locals
            .ptr_eq(&l.fields.struct_fold_safe_locals)
    );
}

// scope.rb:2853–2869 and ADR-0047 — OR the conservative flags.
#[test]
fn preserves_decline_opacity_and_singleton_body_from_either_arm() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    assert!(!l.join(&r, &mut t).fields.declined);
    fields_mut(&mut l).opaque_block_self = true;
    fields_mut(&mut r).singleton_class_body = true;
    fields_mut(&mut r).declined = true;
    for (a, b) in [(&l, &r), (&r, &l)] {
        let j = a.join(b, &mut t).fields;
        assert!(j.opaque_block_self && j.singleton_class_body && j.declined);
    }
}

// scope.rb:760 — `true` wins, then the leftmost non-false symbol.
#[test]
fn joins_block_self_unknown_without_ordering_the_symbolic_marks() {
    use BlockSelfUnknown::*;
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    for (a, b, want) in [
        (Known, Preserved, Preserved),
        (Refinement, Preserved, Refinement),
        (Preserved, Refinement, Preserved),
        (Refinement, Unknown, Unknown),
        (Unknown, Preserved, Unknown),
    ] {
        fields_mut(&mut l).block_self_unknown = a;
        fields_mut(&mut r).block_self_unknown = b;
        assert_eq!(l.join(&r, &mut t).fields.block_self_unknown, want);
    }
}

// scope.rb:2873–2880 — use only the receiver's lexical nesting and exact
// advisory-table handle. Identity keys distinguish distinct AST nodes.
#[test]
fn carries_the_receivers_lexical_nesting_and_advisory_handle() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).lexical_nesting = Some(vector!["L".into()]);
    fields_mut(&mut r).lexical_nesting = Some(vector!["R".into()]);
    fields_mut(&mut l).advisory = Rc::new(AdvisoryTables {
        plugin_typed_calls: hashset![NodeId(1)],
        ..AdvisoryTables::default()
    });
    fields_mut(&mut r).advisory = Rc::new(AdvisoryTables {
        plugin_typed_calls: hashset![NodeId(2)],
        ..AdvisoryTables::default()
    });
    let j = l.join(&r, &mut t).fields;
    assert_eq!(j.lexical_nesting, l.fields.lexical_nesting);
    assert!(Rc::ptr_eq(&j.advisory, &l.fields.advisory));
    assert_eq!(j.advisory.plugin_typed_calls, hashset![NodeId(1)]);
}

// scope.rb:2964 — union both bound origins; receiver wins on collisions.
#[test]
fn unions_local_and_ivar_origins_with_left_precedence() {
    use DynamicOrigin::*;
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).local_origins = hashmap!["x".into() => ExplicitUntyped];
    fields_mut(&mut r).local_origins =
        hashmap!["x".into() => AnalyzerBudgetCutoff, "r".into() => UnsupportedSyntax];
    fields_mut(&mut l).ivar_origins =
        hashmap!["@x".into() => ExplicitUntyped, "@l".into() => UnsupportedSyntax];
    fields_mut(&mut r).ivar_origins = hashmap!["@x".into() => AnalyzerBudgetCutoff];
    let j = l.join(&r, &mut t).fields;
    assert_eq!(
        j.local_origins,
        hashmap!["x".into() => ExplicitUntyped, "r".into() => UnsupportedSyntax]
    );
    assert_eq!(
        j.ivar_origins,
        hashmap!["@x".into() => ExplicitUntyped, "@l".into() => UnsupportedSyntax]
    );
}

// scope.rb:2974 and optimistic_origin.rb:85 — keep only agreed misses on a
// collision, including the actual Ruby nil value; preserve a one-sided miss.
#[test]
fn joins_optimistic_marks_without_inventing_a_miss_value() {
    let mut t = Interner::new();
    let mark = |ty| OptimisticMark {
        cause: OptimisticCause::ImplicitlyReturnsNil,
        miss: Some(ty),
    };
    let nil = t.nil();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).optimistic_locals =
        hashmap!["x".into() => mark(nil), "y".into() => mark(nil), "l".into() => mark(nil)];
    fields_mut(&mut r).optimistic_locals = hashmap!["x".into() => mark(t.false_()), "y".into() => mark(nil)];
    fields_mut(&mut r).optimistic_ivars = hashmap!["@r".into() => mark(nil)];
    let j = l.join(&r, &mut t).fields;
    assert_eq!(
        j.optimistic_locals["x"].cause,
        OptimisticCause::ImplicitlyReturnsNil
    );
    assert_eq!(j.optimistic_locals["x"].miss, None);
    assert_eq!(j.optimistic_locals["y"].miss, Some(nil));
    assert_eq!(j.optimistic_locals["l"].miss, Some(nil));
    assert_eq!(j.optimistic_ivars["@r"].miss, Some(nil));
}

// scope.rb:2984–3005 — `grown` unions only among names present on both edges.
#[test]
fn joins_construction_facts_with_the_grown_exception() {
    use ConstructionFact::*;
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).construction_facts = hashmap![
        "x".into() => hashset![Synthesised, Defaulted, Grown],
        "gone".into() => hashset![Grown],
        "no_agreement".into() => hashset![Defaulted],
    ];
    fields_mut(&mut r).construction_facts =
        hashmap!["x".into() => hashset![Defaulted], "no_agreement".into() => hashset![Synthesised]];
    for (a, b) in [(&l, &r), (&r, &l)] {
        assert_eq!(
            a.join(b, &mut t).fields.construction_facts,
            hashmap!["x".into() => hashset![Defaulted, Grown]]
        );
    }
}

// scope.rb:3124 — repeated ||= marks union by node identity.
#[test]
fn unions_repeated_or_write_sites() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).repeated_or_writes = hashset![NodeId(1), NodeId(2)];
    fields_mut(&mut r).repeated_or_writes = hashset![NodeId(2), NodeId(3)];
    assert_eq!(
        l.join(&r, &mut t).fields.repeated_or_writes,
        hashset![NodeId(1), NodeId(2), NodeId(3)]
    );
}

// scope.rb:2891 — keep the left match frame if present, otherwise the right;
// the frame is shared, not recreated from an equal body.
#[test]
fn shares_the_first_present_match_frame() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    let first = MatchFrame::new(Vec::new());
    let second = MatchFrame::new(Vec::new());
    fields_mut(&mut r).match_frame = Some(second.clone());
    assert!(Rc::ptr_eq(
        l.join(&r, &mut t).fields.match_frame.as_ref().unwrap(),
        &second
    ));
    fields_mut(&mut l).match_frame = Some(first.clone());
    assert!(Rc::ptr_eq(
        l.join(&r, &mut t).fields.match_frame.as_ref().unwrap(),
        &first
    ));
}

#[test]
fn match_frame_carries_parameter_names() {
    let frame = MatchFrame::new_with_parameters(
        Vec::new(),
        Vec::new(),
        vec!["a".to_string(), "b".to_string()],
    );
    assert_eq!(frame.parameter_names(), ["a", "b"]);
    assert!(MatchFrame::new(Vec::new()).parameter_names().is_empty());
}

// scope.rb:2901 — ordered first-occurrence union of refinement modules/unknown.
#[test]
fn unions_declared_refinements_in_order() {
    let mut t = Interner::new();
    let (mut l, mut r) = edges(&t);
    let module = |name: &str| Refinement::Module(name.into());
    fields_mut(&mut l).declared_refinements = vector![module("A"), Refinement::Unknown, module("C")];
    fields_mut(&mut r).declared_refinements = vector![module("C"), module("B"), Refinement::Unknown];
    assert_eq!(
        l.join(&r, &mut t).fields.declared_refinements,
        vector![module("A"), Refinement::Unknown, module("C"), module("B")]
    );
}

// scope.rb:2934 — a non-shared constant narrowing is discarded, not nil-injected.
#[test]
fn joins_only_shared_constant_narrowings() {
    let mut t = Interner::new();
    let (a, b) = (t.int(1), t.int(2));
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).constant_narrowings = hashmap!["::C".into() => a, "D".into() => a];
    fields_mut(&mut r).constant_narrowings = hashmap!["::C".into() => b, "C".into() => b];
    assert_eq!(
        l.join(&r, &mut t).fields.constant_narrowings,
        hashmap!["::C".into() => Algebra::union(&mut t, &[a, b])]
    );
}

// scope.rb:2666,2910 — union restore targets (even a one-sided record), then
// drop records for missing joined bindings, including an unbound `$_`.
#[test]
fn filters_joined_guard_records_by_binding_kind() {
    let mut t = Interner::new();
    let (a, b) = (t.int(1), t.int(2));
    let global = GuardKey::Global("$g".into());
    let last_line = GuardKey::Global("$_".into());
    let ivar = GuardKey::Ivar("@i".into());
    let constant = GuardKey::Constant("C".into());
    let lost_const = GuardKey::Constant("D".into());
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).globals = hashmap!["$g".into() => a, "$_".into() => a];
    fields_mut(&mut r).globals = hashmap!["$g".into() => a, "$_".into() => b];
    fields_mut(&mut l).ivars = hashmap!["@i".into() => a];
    fields_mut(&mut r).ivars = hashmap!["@i".into() => a];
    fields_mut(&mut l).constant_narrowings = hashmap!["C".into() => a, "D".into() => a];
    fields_mut(&mut r).constant_narrowings = hashmap!["C".into() => a];
    fields_mut(&mut l).guard_records = hashmap![global.clone() => a, ivar.clone() => a, last_line.clone() => a, lost_const.clone() => a];
    fields_mut(&mut r).guard_records =
        hashmap![global.clone() => b, constant.clone() => b, last_line => b, lost_const => b];
    let j = l.join(&r, &mut t).fields;
    assert_eq!(
        j.guard_records,
        hashmap![global => Algebra::union(&mut t, &[a, b]), ivar => a, constant => b]
    );
}

// scope.rb:2919 — common guard keys, ordered union of their class lists.
#[test]
fn joins_bot_guard_classes_only_for_common_keys() {
    let mut t = Interner::new();
    let common = BotGuardKey::Guard(GuardKey::Ivar("@i".into()));
    let one = BotGuardKey::Local("x".into());
    let (mut l, mut r) = edges(&t);
    fields_mut(&mut l).bot_guard_classes =
        hashmap![common.clone() => vector!["B".into(), "A".into()], one => vector!["Z".into()]];
    fields_mut(&mut r).bot_guard_classes = hashmap![common.clone() => vector!["A".into(), "C".into()]];
    assert_eq!(
        l.join(&r, &mut t).fields.bot_guard_classes,
        hashmap![common => vector!["B".into(), "A".into(), "C".into()]]
    );
}

// statement_evaluator.rb:9755 and scope.rb:577–611 — nil-injected locals
// rebind, invalidating stale facts, mark records and addresses on that arm.
#[test]
fn nil_injection_runs_local_rebind_invalidations() {
    let mut t = Interner::new();
    let a = t.int(1);
    let local = Var::Local("x".into());
    let key_expr = IndexedKey {
        receiver: Var::Ivar("@h".into()),
        index: Index::KeyExpr {
            root: local.clone(),
            readers: vector!["name".into()],
        },
    };
    let (mut l, _) = edges(&t);
    fields_mut(&mut l).indexed_narrowings =
        hashmap![index("x", "k") => a, key_expr => a, index("other", "k") => a];
    fields_mut(&mut l).method_chain_narrowings = hashmap![chain("x", "m") => a, chain("other", "m") => a];
    fields_mut(&mut l).fact_store = vector![eq_fact("x", a), eq_fact("other", a)];
    fields_mut(&mut l).declaration_sourced.sourced = hashset![local.clone()];
    fields_mut(&mut l).declaration_sourced.gradual_narrowings = hashset!["x".into()];
    fields_mut(&mut l).declaration_sourced.inferred_params = hashset!["x".into()];
    fields_mut(&mut l).declaration_sourced.global_copies = hashmap!["x".into() => vector!["$g".into()]];
    fields_mut(&mut l).published_constant_sourced = hashset![local];
    fields_mut(&mut l).local_origins = hashmap!["x".into() => DynamicOrigin::ExplicitUntyped];
    fields_mut(&mut l).optimistic_locals = hashmap!["x".into() => OptimisticMark {
        cause: OptimisticCause::ImplicitlyReturnsNil, miss: Some(a),
    }];
    fields_mut(&mut l).construction_facts = hashmap!["x".into() => hashset![ConstructionFact::Grown]];
    fields_mut(&mut l).bot_guard_classes = hashmap![BotGuardKey::Local("x".into()) => vector!["A".into()]];
    let mut r = l.clone();
    fields_mut(&mut r).locals.insert("x".into(), a);
    let aug = l.fields.inject_missing_locals(&r.fields.locals, t.nil());
    assert_eq!(aug.locals["x"], t.nil());
    assert!(aug.declaration_sourced.sourced.is_empty());
    assert!(aug.declaration_sourced.gradual_narrowings.is_empty());
    assert!(aug.declaration_sourced.global_copies.is_empty());
    assert!(aug.declaration_sourced.inferred_params.contains("x"));
    assert!(aug.published_constant_sourced.is_empty());
    assert!(aug.local_origins.is_empty());
    assert!(aug.optimistic_locals.is_empty());
    assert!(aug.construction_facts.is_empty());
    assert!(aug.bot_guard_classes.is_empty());
    let j = l.join_with_nil_injection(&r, &mut t).fields;
    assert_eq!(j.indexed_narrowings, hashmap![index("other", "k") => a]);
    assert_eq!(
        j.method_chain_narrowings,
        hashmap![chain("other", "m") => a]
    );
    assert_eq!(j.fact_store, vector![eq_fact("other", a)]);
    assert_eq!(l.fields.indexed_narrowings.len(), 3);
}

// scope.rb:577–611 — a single local write runs exactly the nil-injection
// rebind invalidations, except that inferred-param taint is sticky.
#[test]
fn with_local_rebind_invalidates_what_depends_on_the_old_binding() {
    let mut t = Interner::new();
    let (old, new) = (t.int(1), t.int(2));
    let local = Var::Local("x".into());
    let key_expr = IndexedKey {
        receiver: Var::Ivar("@h".into()),
        index: Index::KeyExpr {
            root: local.clone(),
            readers: vector!["name".into()],
        },
    };
    let (mut scope, _) = edges(&t);
    fields_mut(&mut scope).locals.insert("x".into(), old);
    fields_mut(&mut scope).fact_store = vector![eq_fact("x", old), eq_fact("other", old)];
    fields_mut(&mut scope).indexed_narrowings =
        hashmap![index("x", "k") => old, key_expr => old, index("other", "k") => old];
    fields_mut(&mut scope).method_chain_narrowings =
        hashmap![chain("x", "m") => old, chain("other", "m") => old];
    fields_mut(&mut scope).declaration_sourced.sourced = hashset![local.clone()];
    fields_mut(&mut scope).declaration_sourced.gradual_narrowings = hashset!["x".into()];
    fields_mut(&mut scope).declaration_sourced.inferred_params = hashset!["x".into()];
    fields_mut(&mut scope).declaration_sourced.global_copies = hashmap!["x".into() => vector!["$g".into()]];
    fields_mut(&mut scope).published_constant_sourced = hashset![local];
    fields_mut(&mut scope).construction_facts = hashmap!["x".into() => hashset![ConstructionFact::Grown]];
    fields_mut(&mut scope).local_origins = hashmap!["x".into() => DynamicOrigin::ExplicitUntyped];
    fields_mut(&mut scope).optimistic_locals = hashmap!["x".into() => OptimisticMark {
        cause: OptimisticCause::ImplicitlyReturnsNil, miss: Some(old),
    }];
    fields_mut(&mut scope).bot_guard_classes =
        hashmap![BotGuardKey::Local("x".into()) => vector!["A".into()]];

    let rebound = scope.with_local("x", new);
    assert_eq!(rebound.local("x"), Some(new));
    assert_eq!(rebound.fields.fact_store, vector![eq_fact("other", old)]);
    assert_eq!(
        rebound.fields.indexed_narrowings,
        hashmap![index("other", "k") => old]
    );
    assert_eq!(
        rebound.fields.method_chain_narrowings,
        hashmap![chain("other", "m") => old]
    );
    assert!(rebound.fields.declaration_sourced.sourced.is_empty());
    assert!(
        rebound
            .fields
            .declaration_sourced
            .gradual_narrowings
            .is_empty()
    );
    assert!(rebound.fields.declaration_sourced.global_copies.is_empty());
    assert!(
        rebound
            .fields
            .declaration_sourced
            .inferred_params
            .contains("x")
    );
    assert!(rebound.fields.published_constant_sourced.is_empty());
    assert!(rebound.fields.construction_facts.is_empty());
    assert!(rebound.fields.local_origins.is_empty());
    assert!(rebound.fields.optimistic_locals.is_empty());
    assert!(rebound.fields.bot_guard_classes.is_empty());
}

// scope.rb:930 — a mutation keeps construction / declaration / optimistic
// marks (same object) but still drops indexed/chain/origin/published-constant.
#[test]
fn with_mutated_local_keeps_marks_the_write_would_drop() {
    let mut t = Interner::new();
    let (old, new) = (t.int(1), t.int(2));
    let local = Var::Local("x".into());
    let (mut scope, _) = edges(&t);
    fields_mut(&mut scope).locals.insert("x".into(), old);
    fields_mut(&mut scope).indexed_narrowings = hashmap![index("x", "k") => old, index("other", "k") => old];
    fields_mut(&mut scope).method_chain_narrowings =
        hashmap![chain("x", "m") => old, chain("other", "m") => old];
    fields_mut(&mut scope).declaration_sourced.sourced = hashset![local.clone()];
    fields_mut(&mut scope).declaration_sourced.gradual_narrowings = hashset!["x".into()];
    fields_mut(&mut scope).published_constant_sourced = hashset![local];
    fields_mut(&mut scope).construction_facts = hashmap!["x".into() => hashset![ConstructionFact::Synthesised]];
    fields_mut(&mut scope).local_origins = hashmap!["x".into() => DynamicOrigin::ExplicitUntyped];
    fields_mut(&mut scope).optimistic_locals = hashmap!["x".into() => OptimisticMark {
        cause: OptimisticCause::ImplicitlyReturnsNil, miss: Some(old),
    }];
    fields_mut(&mut scope).bot_guard_classes =
        hashmap![BotGuardKey::Local("x".into()) => vector!["A".into()]];
    fields_mut(&mut scope).declined_locals = hashset!["x".into()];

    let rebound = scope.with_mutated_local("x", new);
    assert_eq!(rebound.local("x"), Some(new));
    assert_eq!(
        rebound.fields.indexed_narrowings,
        hashmap![index("other", "k") => old]
    );
    assert_eq!(
        rebound.fields.method_chain_narrowings,
        hashmap![chain("other", "m") => old]
    );
    assert!(rebound.fields.declaration_sourced.sourced.contains(&Var::Local("x".into())));
    assert!(rebound.fields.declaration_sourced.gradual_narrowings.contains("x"));
    assert!(rebound.construction_fact("x", ConstructionFact::Synthesised));
    assert!(rebound.fields.optimistic_locals.contains_key("x"));
    assert!(rebound.fields.declined_locals.contains("x"));
    assert!(rebound.fields.published_constant_sourced.is_empty());
    assert!(rebound.fields.local_origins.is_empty());
    assert!(rebound.fields.bot_guard_classes.is_empty());
}

// scope.rb:537 — with_construction_fact is applied after with_local, which
// dropped the old binding's facts.
#[test]
fn with_construction_fact_stamps_after_a_write() {
    let mut t = Interner::new();
    let ty = t.int(1);
    let scope = Scope::new(&t)
        .with_local("a", ty)
        .with_construction_fact("a", ConstructionFact::Synthesised);
    assert!(scope.construction_fact("a", ConstructionFact::Synthesised));
    assert!(!scope.construction_fact("a", ConstructionFact::Grown));
    let grown = scope.with_construction_fact("a", ConstructionFact::Grown);
    assert!(grown.construction_fact("a", ConstructionFact::Synthesised));
    assert!(grown.construction_fact("a", ConstructionFact::Grown));
    let rebound = grown.with_local("a", ty);
    assert!(!rebound.construction_fact("a", ConstructionFact::Synthesised));
    assert!(!rebound.construction_fact("a", ConstructionFact::Grown));
}

// ---------------------------------------------------------------------------
// v0.5.1 Phase 1.5 (N1, first half): FieldPolicy contract + write stamps.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet};

use super::field_policy::{
    self, FailClosed, FieldClass, PortField, RunPointPolicy, FAIL_CLOSED, ROWS,
    RUN_POINT_POLICIES,
};

#[derive(Debug, PartialEq)]
struct ParsedFieldRow {
    class: String,
    fail_closed: String,
    run_point: String,
    deferred_entry: String,
    reason: String,
}

#[derive(Debug, PartialEq)]
struct ParsedFieldPolicy {
    rows: Vec<(String, ParsedFieldRow)>,
    fail_closed: BTreeMap<String, String>,
    run_point_policies: Vec<String>,
}

struct RubyCursor<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> RubyCursor<'a> {
    fn new(src: &'a str, pos: usize) -> Self {
        Self { src, pos }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_trivia(&mut self) {
        loop {
            let trimmed = self.rest().trim_start();
            self.pos = self.src.len() - trimmed.len();
            if self.rest().starts_with('#') {
                match self.rest().find('\n') {
                    Some(newline) => self.pos += newline + 1,
                    None => self.pos = self.src.len(),
                }
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.rest().starts_with(s) {
            self.pos += s.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, s: &str) {
        assert!(
            self.eat(s),
            "expected {s:?} at {:?}",
            &self.rest()[..self.rest().len().min(40)]
        );
    }

    fn ident(&mut self) -> String {
        let start = self.pos;
        while let Some(c) = self.rest().chars().next() {
            if c.is_ascii_alphanumeric() || c == '_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        assert!(self.pos > start, "expected an identifier at {:?}", self.rest());
        self.src[start..self.pos].to_string()
    }

    fn symbol(&mut self) -> String {
        self.expect(":");
        self.ident()
    }

    fn ruby_string(&mut self) -> String {
        self.expect("\"");
        let start = self.pos;
        while let Some(c) = self.rest().chars().next() {
            if c == '"' {
                let out = self.src[start..self.pos].to_string();
                self.pos += 1;
                return out;
            }
            assert_ne!(c, '\\', "unexpected escape in a field_policy reason");
            self.pos += c.len_utf8();
        }
        panic!("unterminated Ruby string");
    }
}

fn parse_field_policy(src: &str) -> ParsedFieldPolicy {
    let rows_start = src.find("ROWS = {").expect("ROWS = { in field_policy.rb");
    let mut c = RubyCursor::new(src, rows_start + "ROWS = {".len());
    let mut rows = Vec::new();
    loop {
        c.skip_trivia();
        if c.eat("}") {
            break;
        }
        if c.eat(",") {
            continue;
        }
        let name = c.ident();
        c.expect(":");
        c.skip_trivia();
        c.expect("{");
        let mut row = ParsedFieldRow {
            class: String::new(),
            fail_closed: String::new(),
            run_point: String::new(),
            deferred_entry: String::new(),
            reason: String::new(),
        };
        loop {
            c.skip_trivia();
            if c.eat("}") {
                break;
            }
            let key = c.ident();
            c.expect(":");
            c.skip_trivia();
            match key.as_str() {
                "class" => row.class = c.symbol(),
                "fail_closed" => row.fail_closed = c.symbol(),
                "run_point" => row.run_point = c.symbol(),
                "deferred_entry" => row.deferred_entry = c.symbol(),
                "reason" => {
                    let mut reason = String::new();
                    loop {
                        reason.push_str(&c.ruby_string());
                        c.skip_trivia();
                        if c.eat("\\") {
                            c.skip_trivia();
                        } else {
                            break;
                        }
                    }
                    row.reason = reason;
                }
                other => panic!("unexpected field_policy row key {other:?}"),
            }
            c.skip_trivia();
            c.eat(",");
        }
        rows.push((name, row));
        c.skip_trivia();
        c.eat(",");
    }

    let fc_start = src
        .find("FAIL_CLOSED = {")
        .expect("FAIL_CLOSED = { in field_policy.rb");
    let mut c = RubyCursor::new(src, fc_start + "FAIL_CLOSED = {".len());
    let mut fail_closed = BTreeMap::new();
    loop {
        c.skip_trivia();
        if c.eat("}") {
            break;
        }
        if c.eat(",") {
            continue;
        }
        let class = c.ident();
        c.expect(":");
        c.skip_trivia();
        let value = c.symbol();
        fail_closed.insert(class, value);
        c.skip_trivia();
        c.eat(",");
    }

    let rp_start = src
        .find("RUN_POINT_POLICIES = %i[")
        .expect("RUN_POINT_POLICIES = %i[ in field_policy.rb");
    let rp = &src[rp_start + "RUN_POINT_POLICIES = %i[".len()..];
    let end = rp.find(']').expect("closing ] of RUN_POINT_POLICIES");
    let run_point_policies = rp[..end]
        .split_whitespace()
        .map(str::to_string)
        .collect();

    ParsedFieldPolicy {
        rows,
        fail_closed,
        run_point_policies,
    }
}

fn field_class_from_symbol(sym: &str) -> FieldClass {
    match sym {
        "binding" => FieldClass::Binding,
        "fact" => FieldClass::Fact,
        "mark" => FieldClass::Mark,
        "frame" => FieldClass::Frame,
        "side_table" => FieldClass::SideTable,
        "environment" => FieldClass::Environment,
        other => panic!("unknown field class {other:?}"),
    }
}

fn fail_closed_from_symbol(sym: &str) -> FailClosed {
    match sym {
        "dynamic_top" => FailClosed::DynamicTop,
        "absent" => FailClosed::Absent,
        "own_join" => FailClosed::OwnJoin,
        "entry" => FailClosed::Entry,
        "shared" => FailClosed::Shared,
        other => panic!("unknown fail_closed value {other:?}"),
    }
}

fn policy_from_symbol(sym: &str) -> RunPointPolicy {
    match sym {
        "keep" => RunPointPolicy::Keep,
        "restore" => RunPointPolicy::Restore,
        "floor" => RunPointPolicy::Floor,
        "reset" => RunPointPolicy::Reset,
        other => panic!("unknown run-point policy {other:?}"),
    }
}

fn committed_field_policy() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/v051/field_policy.rb"
    ))
    .expect("committed v0.5.1 field_policy.rb copy")
}

// Test (a): the committed v0.5.1 copy parses in Rust (no Ruby) and the port
// table matches row-for-row — a missing or extra row fails.
#[test]
fn field_policy_rows_match_the_committed_v051_copy() {
    let parsed = parse_field_policy(&committed_field_policy());

    let upstream: Vec<_> = ROWS.iter().filter(|row| row.upstream).collect();
    assert_eq!(upstream.len(), 33, "33 upstream rows");
    assert_eq!(parsed.rows.len(), 33, "33 parsed rows");
    let rust_names: BTreeSet<&str> = upstream.iter().map(|row| row.field).collect();
    let parsed_names: BTreeSet<&str> = parsed.rows.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        rust_names, parsed_names,
        "missing or extra upstream FieldPolicy row"
    );

    for (name, expected) in &parsed.rows {
        let row = upstream
            .iter()
            .find(|row| row.field == name)
            .unwrap_or_else(|| panic!("no Rust row for {name}"));
        assert_eq!(row.class, field_class_from_symbol(&expected.class), "{name}");
        assert_eq!(
            row.fail_closed,
            fail_closed_from_symbol(&expected.fail_closed),
            "{name}"
        );
        assert_eq!(
            row.run_point,
            policy_from_symbol(&expected.run_point),
            "{name}"
        );
        assert_eq!(
            row.deferred_entry,
            policy_from_symbol(&expected.deferred_entry),
            "{name}"
        );
        assert_eq!(row.reason, expected.reason, "{name}");
    }

    let port_internal: BTreeSet<&str> = ROWS
        .iter()
        .filter(|row| !row.upstream)
        .map(|row| row.field)
        .collect();
    // The ten port-internal fields with no upstream row.
    let expected_internal: BTreeSet<&str> = [
        "collection_classes",
        "class_narrowings",
        "class_assertions",
        "chain_class_narrowings",
        "chain_class_origins",
        "chain_class_guards",
        "class_narrowing_origins",
        "widened_class_guards",
        "declined",
        "declined_locals",
    ]
    .into_iter()
    .collect();
    assert_eq!(port_internal, expected_internal);

    assert_eq!(parsed.fail_closed.len(), 6);
    for (class, fail_closed) in FAIL_CLOSED {
        let symbol = match class {
            FieldClass::Binding => "binding",
            FieldClass::Fact => "fact",
            FieldClass::Mark => "mark",
            FieldClass::Frame => "frame",
            FieldClass::SideTable => "side_table",
            FieldClass::Environment => "environment",
        };
        let value = match fail_closed {
            FailClosed::DynamicTop => "dynamic_top",
            FailClosed::Absent => "absent",
            FailClosed::OwnJoin => "own_join",
            FailClosed::Entry => "entry",
            FailClosed::Shared => "shared",
        };
        assert_eq!(
            parsed.fail_closed.get(symbol).map(String::as_str),
            Some(value),
            "FAIL_CLOSED[{symbol}]"
        );
    }
    assert_eq!(
        RUN_POINT_POLICIES.to_vec(),
        parsed
            .run_point_policies
            .iter()
            .map(|sym| policy_from_symbol(sym))
            .collect::<Vec<_>>()
    );
}

// The FAIL_CLOSED = f(class) invariant (upstream field_policy_spec.rb line c),
// plus every row's policy membership and non-empty reason.
#[test]
fn field_policy_fail_closed_is_a_function_of_class() {
    assert_eq!(FAIL_CLOSED.len(), FieldClass::ALL.len());
    for (class, fail_closed) in FAIL_CLOSED {
        assert_eq!(class.fail_closed(), fail_closed);
    }
    for row in ROWS {
        assert_eq!(
            row.fail_closed,
            row.class.fail_closed(),
            "row {} fail_closed must follow its class",
            row.field
        );
        assert!(
            RUN_POINT_POLICIES.contains(&row.run_point),
            "row {} run_point {:?} not in RUN_POINT_POLICIES",
            row.field,
            row.run_point
        );
        assert!(
            RUN_POINT_POLICIES.contains(&row.deferred_entry),
            "row {} deferred_entry {:?} not in RUN_POINT_POLICIES",
            row.field,
            row.deferred_entry
        );
        assert!(!row.reason.trim().is_empty(), "row {} has no reason", row.field);
    }
    let unmodelled: Vec<&str> = ROWS
        .iter()
        .filter(|row| matches!(row.port, PortField::Unmodelled))
        .map(|row| row.field)
        .collect();
    assert_eq!(unmodelled, vec!["source_path", "environment", "discovery"]);
}

// Test (b): the port analogue of FieldPolicy.check!, both directions.
#[test]
fn field_policy_check_covers_every_scope_fields_field_both_directions() {
    assert_eq!(ScopeFields::FIELD_NAMES.len(), 37);
    let unique: BTreeSet<&str> = ScopeFields::FIELD_NAMES.iter().copied().collect();
    assert_eq!(unique.len(), ScopeFields::FIELD_NAMES.len());
    field_policy::check(ScopeFields::FIELD_NAMES)
        .unwrap_or_else(|err| panic!("ScopeFields::FIELD_NAMES must pass check: {err}"));

    let mut with_new = ScopeFields::FIELD_NAMES.to_vec();
    with_new.push("new_field");
    let err = field_policy::check(&with_new).expect_err("a field without a row must fail");
    assert!(err.contains("new_field"), "{err}");

    let without_locals: Vec<&str> = ScopeFields::FIELD_NAMES
        .iter()
        .copied()
        .filter(|field| *field != "locals")
        .collect();
    let err = field_policy::check(&without_locals).expect_err("a row naming no field must fail");
    assert!(err.contains("locals"), "{err}");

    for row in ROWS {
        if let PortField::Modelled(name) = row.port {
            assert!(
                ScopeFields::FIELD_NAMES.contains(&name),
                "row {} names unknown port field {name}",
                row.field
            );
        }
    }
}

// Submodule equality check: absent at the v0.4.9 pin (skip loudly), armed once
// the pin carries the v0.5.1 file.
#[test]
fn field_policy_committed_copy_matches_the_submodule_when_present() {
    let reference = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../reference/rigor");
    let path = reference.join("lib/rigor/scope/field_policy.rb");
    if !path.is_file() {
        eprintln!(
            "skipping field-policy submodule check: {} absent — the v0.4.9 pin \
             predates the file; the v0.5.1 pin bump arms it",
            path.display()
        );
        return;
    }
    let committed = committed_field_policy();
    let pinned = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
    let a = parse_field_policy(&committed);
    let b = parse_field_policy(&pinned);
    assert_eq!(
        a, b,
        "committed field_policy.rb copy desynced from the pinned reference"
    );
}

// --- Write stamps (plan I1): unit tests only, no reader. -------------------

#[test]
fn write_stamps_are_fresh_per_write_and_stable_across_clone() {
    let mut t = Interner::new();
    let ty = t.int(1);
    let base = Scope::new(&t);
    assert!(base.fields.local_stamps.is_empty());
    let a = base.with_local("x", ty);
    let cloned = a.clone();
    assert_eq!(
        a.fields.local_stamps.get("x"),
        cloned.fields.local_stamps.get("x"),
        "clone keeps the entry's stamp"
    );
    // Two writes of the SAME TypeId are different writes (I1: identity, not
    // structural type equality).
    let b = a.with_local("x", ty);
    assert_ne!(
        a.fields.local_stamps.get("x"),
        b.fields.local_stamps.get("x")
    );
    // An unrelated ivar write leaves the local's stamp alone.
    let c = b.with_ivar("@i", ty);
    assert_eq!(
        b.fields.local_stamps.get("x"),
        c.fields.local_stamps.get("x")
    );
    assert!(c.fields.ivar_stamps.contains_key("@i"));
    let d = c.with_ivar("@i", ty);
    assert_ne!(
        c.fields.ivar_stamps.get("@i"),
        d.fields.ivar_stamps.get("@i")
    );
    let e = d.with_cvar("@@c", ty);
    assert_ne!(
        d.fields.cvar_stamps.get("@@c"),
        e.fields.cvar_stamps.get("@@c")
    );
    let f = e.with_global("$g", ty);
    assert_ne!(
        e.fields.global_stamps.get("$g"),
        f.fields.global_stamps.get("$g")
    );
}

#[test]
fn narrowing_write_stamps_are_fresh_even_when_the_type_is_equal() {
    let mut t = Interner::new();
    let ty = t.int(1);
    let key = Scalar::Sym("a".into());
    let base = Scope::new(&t);
    let a = base.with_indexed_narrowing(ChainReceiverKind::Local, "h", &key, ty);
    let b = a.with_indexed_narrowing(ChainReceiverKind::Local, "h", &key, ty);
    let indexed_key = IndexedKey::new(ChainReceiverKind::Local, "h", &key);
    assert_ne!(
        a.fields.indexed_narrowing_stamps.get(&indexed_key),
        b.fields.indexed_narrowing_stamps.get(&indexed_key)
    );
    let c = b.with_method_chain_narrowing(ChainReceiverKind::Local, "h", "first", ty);
    let d = c.with_method_chain_narrowing(ChainReceiverKind::Local, "h", "first", ty);
    let chain_key = ChainKey {
        receiver: Var::Local("h".into()),
        method: "first".into(),
    };
    assert_ne!(
        c.fields.method_chain_narrowing_stamps.get(&chain_key),
        d.fields.method_chain_narrowing_stamps.get(&chain_key)
    );
    let e = d.with_constant_narrowing("LIM", ty, t.nil());
    let f = e.with_constant_narrowing("LIM", ty, t.nil());
    assert_ne!(
        e.fields.constant_narrowing_stamps.get("LIM"),
        f.fields.constant_narrowing_stamps.get("LIM")
    );
    // An unrelated write does not disturb a narrowing entry's stamp.
    let g = f.with_ivar("@i", ty);
    assert_eq!(
        f.fields.constant_narrowing_stamps.get("LIM"),
        g.fields.constant_narrowing_stamps.get("LIM")
    );
}

#[test]
fn mark_table_stamps_bump_only_for_their_own_transition() {
    let mut t = Interner::new();
    let ty = t.int(1);
    let base = Scope::new(&t);
    let local = base.with_local("x", ty);

    let optimistic =
        local.with_optimistic_local("x", Some(OptimisticCause::Copied), None);
    assert_ne!(
        local.fields.optimistic_locals_stamp,
        optimistic.fields.optimistic_locals_stamp
    );
    assert_eq!(
        local.fields.optimistic_ivars_stamp,
        optimistic.fields.optimistic_ivars_stamp
    );
    assert_eq!(
        local.fields.construction_facts_stamp,
        optimistic.fields.construction_facts_stamp
    );

    let ivar = optimistic.with_ivar("@i", ty);
    assert_eq!(
        optimistic.fields.optimistic_locals_stamp,
        ivar.fields.optimistic_locals_stamp,
        "an unrelated ivar write leaves the optimistic_locals table stamp alone"
    );

    let optimistic_ivar =
        ivar.with_optimistic_ivar("@i", Some(OptimisticCause::Copied), None);
    assert_ne!(
        ivar.fields.optimistic_ivars_stamp,
        optimistic_ivar.fields.optimistic_ivars_stamp
    );
    assert_eq!(
        ivar.fields.optimistic_locals_stamp,
        optimistic_ivar.fields.optimistic_locals_stamp
    );

    let constructed = optimistic_ivar.with_construction_fact("x", ConstructionFact::Synthesised);
    assert_ne!(
        optimistic_ivar.fields.construction_facts_stamp,
        constructed.fields.construction_facts_stamp
    );
    assert_eq!(
        optimistic_ivar.fields.optimistic_ivars_stamp,
        constructed.fields.optimistic_ivars_stamp
    );

    // A guard-record insert bumps guard_records' stamp only.
    let narrowed = constructed.with_constant_narrowing("LIM", ty, t.nil());
    assert_ne!(
        constructed.fields.guard_records_stamp,
        narrowed.fields.guard_records_stamp
    );
    assert_eq!(
        constructed.fields.optimistic_locals_stamp,
        narrowed.fields.optimistic_locals_stamp
    );
    let forgotten = narrowed.forget_guard_narrowings(&mut t);
    assert_ne!(
        narrowed.fields.guard_records_stamp,
        forgotten.fields.guard_records_stamp
    );

    // A local write drops the optimistic_locals mark and bumps that table's
    // stamp, while leaving the optimistic_ivars stamp alone.
    let rebound = narrowed.with_local("x", ty);
    assert_ne!(
        narrowed.fields.optimistic_locals_stamp,
        rebound.fields.optimistic_locals_stamp
    );
    assert_eq!(
        narrowed.fields.optimistic_ivars_stamp,
        rebound.fields.optimistic_ivars_stamp
    );

    // Advisory optimistic_origins: shared interior mutation bumps its stamp.
    let before = *base.fields.advisory.optimistic_origins_stamp.borrow();
    base.record_optimistic_origin(NodeId(1), OptimisticCause::Copied);
    let after = *base.fields.advisory.optimistic_origins_stamp.borrow();
    assert_ne!(before, after);
    let shared_clone = base.clone();
    assert_eq!(
        *shared_clone.fields.advisory.optimistic_origins_stamp.borrow(),
        after,
        "advisory stamps are shared across clones"
    );
}

#[test]
fn join_keeps_identical_entry_stamps_and_freshens_a_union() {
    let mut t = Interner::new();
    let (one, two) = (t.int(1), t.int(2));
    let base = Scope::new(&t);
    let a = base.with_local("x", one);
    let same = a.join(&a.clone(), &mut t);
    assert_eq!(
        same.fields.local_stamps.get("x"),
        a.fields.local_stamps.get("x")
    );
    let b = base.with_local("x", two);
    let joined = a.join(&b, &mut t);
    assert_ne!(
        joined.fields.local_stamps.get("x"),
        a.fields.local_stamps.get("x")
    );
    assert_ne!(
        joined.fields.local_stamps.get("x"),
        b.fields.local_stamps.get("x")
    );
}
// --- ADR-139 R2 raise edge (raise_edge_spec.rb) ---------------------------

fn raise_edge_clause(
    entry: &Scope,
    source: &Scope,
    interner: &mut Interner,
    in_block: bool,
) -> Scope {
    use rigor_parse::{lower, parse, Node};
    let ast = lower(&parse(b"xs.each { |x| run }"));
    let body = match ast.get(ast.root()) {
        Node::Program { body, .. } => body.clone(),
        _ => Vec::new(),
    };
    let mut collector = crate::raise_sources::collector(&ast, &body, entry);
    if in_block {
        let run = ast
            .iter()
            .find_map(|(id, node)| match node {
                Node::Call { method, .. } if method == "run" => Some(id),
                _ => None,
            })
            .expect("block body call");
        collector.record(run, source);
    } else {
        collector.push(source);
    }
    entry.at_raise_edge(&collector, false, None, interner)
}

#[test]
fn raise_edge_marks_intersect_and_hide_block_locals() {
    let mut t = Interner::new();
    let string = {
        let class = rigor_index::CoreIndex::new().class_id("String").unwrap();
        t.intern(Type::Nominal { class, args: vec![] })
    };
    let empty = Scope::new(&t);
    let bound = empty
        .with_local("x", string)
        .with_local("y", string)
        .with_ivar("@x", string);
    let mut marked = bound.clone();
    {
        let fields = fields_mut(&mut marked);
        fields
            .declaration_sourced
            .sourced
            .insert(Var::Local("x".into()));
        fields.declaration_sourced_stamp = WriteStamp::next();
    }
    let marked = marked.with_construction_fact("x", ConstructionFact::Synthesised);
    let entered = raise_edge_clause(&marked, &bound, &mut t, false);
    assert!(entered.fields.declaration_sourced.sourced.is_empty());
    assert!(!entered.construction_fact("x", ConstructionFact::Synthesised));
    let kept = raise_edge_clause(&marked, &marked, &mut t, false);
    assert!(kept.construction_fact("x", ConstructionFact::Synthesised));

    let optimistic = bound.with_optimistic_local("x", Some(OptimisticCause::Copied), None);
    let entered = raise_edge_clause(&bound, &optimistic, &mut t, false);
    assert!(entered.optimistic_local("x").is_some());

    let source = bound
        .with_optimistic_local("x", Some(OptimisticCause::Copied), None)
        .with_optimistic_local("y", Some(OptimisticCause::Copied), None);
    let entered = raise_edge_clause(&marked, &source, &mut t, true);
    assert_eq!(
        entered.fields.declaration_sourced.sourced,
        marked.fields.declaration_sourced.sourced
    );
    assert!(entered.construction_fact("x", ConstructionFact::Synthesised));
    assert!(entered.optimistic_local("x").is_none());
    assert!(entered.optimistic_local("y").is_some());
}

#[test]
fn raise_edge_keeps_and_drops_fact_sets() {
    let mut t = Interner::new();
    let string = {
        let class = rigor_index::CoreIndex::new().class_id("String").unwrap();
        t.intern(Type::Nominal { class, args: vec![] })
    };
    let one = t.int(1);
    let bound = Scope::new(&t)
        .with_local("x", string)
        .with_local("y", string)
        .with_ivar("@x", string);
    let fact = Rc::new(Fact {
        bucket: FactBucket::Relational,
        targets: vector![FactTarget::Variable(Var::Local("x".into()))],
        predicate: "<".into(),
        payload: Some(FactPayload::Type(one)),
        positive: true,
        stability: "stable".into(),
    });
    let mut entry = bound.clone();
    {
        let fields = fields_mut(&mut entry);
        fields.fact_store = vector![fact];
        fields.bot_guard_classes = hashmap![
            BotGuardKey::Local("x".into()) => vector!["Integer".into()]
        ];
        fields.struct_fold_safe_locals = hashset!["x".into()];
    }
    let entered = raise_edge_clause(&entry, &entry.with_local("z", string), &mut t, false);
    assert_eq!(entered.fields.fact_store.len(), 1);
    assert_eq!(
        entered.fields.bot_guard_classes.get(&BotGuardKey::Local("x".into())),
        Some(&vector!["Integer".into()])
    );
    assert_eq!(entered.fields.struct_fold_safe_locals, hashset!["x".into()]);
    let dropped = raise_edge_clause(&entry, &bound, &mut t, false);
    assert!(dropped.fields.fact_store.is_empty());
    assert!(dropped.fields.bot_guard_classes.is_empty());
    assert!(dropped.fields.struct_fold_safe_locals.is_empty());
}

#[test]
fn raise_edge_drops_the_ivar_guard_record_and_floors_unbound_names() {
    let mut t = Interner::new();
    let string = {
        let class = rigor_index::CoreIndex::new().class_id("String").unwrap();
        t.intern(Type::Nominal { class, args: vec![] })
    };
    let nil = t.nil();
    let three = t.int(3);
    let bound = Scope::new(&t)
        .with_local("x", string)
        .with_ivar("@x", string);
    let guarded = bound.with_guarded_ivar("@x", string, nil);
    let moved = guarded.with_ivar("@x", three);
    let entered = raise_edge_clause(&guarded, &moved, &mut t, false);
    let untyped = t.untyped();
    assert_eq!(entered.forget_guard_narrowings(&mut t).ivar("@x"), Some(untyped));

    let matched = bound.with_global("$~", string);
    let entered = raise_edge_clause(&matched, &matched.forget_match_globals(), &mut t, false);
    assert_eq!(entered.global("$~"), Some(untyped));
}

#[test]
fn raise_edge_keeps_a_constant_narrowing_under_the_same_guard_record() {
    let mut t = Interner::new();
    let string = {
        let class = rigor_index::CoreIndex::new().class_id("String").unwrap();
        t.intern(Type::Nominal { class, args: vec![] })
    };
    let nil = t.nil();
    let before_guard = Algebra::union(&mut t, &[string, nil]);
    let entry = Scope::new(&t).with_constant_narrowing("LIMIT", string, before_guard);
    let narrower = t.intern(Type::Constant(Scalar::Str("a".to_string())));
    let source = entry.with_constant_narrowing("LIMIT", narrower, before_guard);
    let entered = raise_edge_clause(&entry, &source, &mut t, false);
    assert_eq!(entered.constant_narrowing("LIMIT"), Some(string));

    let rebound = entry.without_constant_narrowing("LIMIT");
    let other = t.intern(Type::Constant(Scalar::Str("a".to_string())));
    let source = rebound.with_constant_narrowing("LIMIT", other, other);
    let entered = raise_edge_clause(&rebound, &source, &mut t, false);
    assert_eq!(entered.constant_narrowing("LIMIT"), None);
    let entered = raise_edge_clause(&rebound, &rebound, &mut t, false);
    assert_eq!(entered.constant_narrowing("LIMIT"), None);
}

#[test]
fn guard_record_stamps_track_per_entry_identity() {
    let mut t = Interner::new();
    let string = t.intern(Type::Constant(Scalar::Str("s".to_string())));
    let narrower = t.intern(Type::Constant(Scalar::Str("a".to_string())));
    let nil = t.nil();
    let base = Scope::new(&t);
    let narrowed = base.with_constant_narrowing("LIMIT", string, nil);
    let same_guard = narrowed.with_constant_narrowing("LIMIT", narrower, nil);
    let key = GuardKey::Constant("LIMIT".into());
    assert_eq!(
        narrowed.fields.guard_record_stamps.get(&key),
        same_guard.fields.guard_record_stamps.get(&key),
        "the same guard record keeps its per-entry stamp"
    );
    assert_ne!(
        narrowed.fields.constant_narrowing_stamps.get("LIMIT"),
        same_guard.fields.constant_narrowing_stamps.get("LIMIT")
    );
    let different = base.with_constant_narrowing("LIMIT", string, nil);
    let changed = different
        .without_constant_narrowing("LIMIT")
        .with_constant_narrowing("LIMIT", string, nil);
    assert_ne!(
        different.fields.guard_record_stamps.get(&key),
        changed.fields.guard_record_stamps.get(&key),
        "a removed and re-added guard record is a fresh record"
    );
}

#[test]
fn with_rejoined_locals_preserves_the_stamp_of_an_unchanged_type() {
    let mut t = Interner::new();
    let one = t.int(1);
    let two = t.int(2);
    let base = Scope::new(&t).with_local("x", one);
    let stamp = base.fields.local_stamps.get("x").copied();
    let rejoined = base.with_rejoined_locals(&[("x".to_string(), one)]);
    assert_eq!(rejoined.fields.local_stamps.get("x").copied(), stamp);
    let changed = base.with_rejoined_locals(&[("x".to_string(), two)]);
    assert_ne!(changed.fields.local_stamps.get("x").copied(), stamp);
}

#[test]
fn raise_edge_or_write_abstention_respects_falsey_admission() {
    use crate::raise_sources::{ChainWrite, Collector, RaiseView};
    let mut t = Interner::new();
    let index = rigor_index::CoreIndex::new();
    let class = index.class_id("String").unwrap();
    let string = t.intern(Type::Nominal { class, args: vec![] });
    let nil = t.nil();
    let maybe = Algebra::union(&mut t, &[string, nil]);
    let typer = crate::Typer::new(&index);
    let key = Scalar::Sym("k".into());

    let entry = Scope::new(&t)
        .with_ivar("@h", t.untyped())
        .with_indexed_narrowing(ChainReceiverKind::Ivar, "@h", &key, string);
    let source = entry.with_indexed_narrowing(ChainReceiverKind::Ivar, "@h", &key, string);
    let view = Rc::new(RaiseView {
        locals: std::collections::HashSet::new(),
        writes: std::collections::HashSet::from([ChainWrite::IndexOr(ChainReceiverKind::Ivar, "@h".into())]),
    });
    let collector = Collector {
        frame: std::collections::HashMap::from([(NodeId(1), Some(Rc::clone(&view)))]),
        entry: entry.clone(),
        scopes: vec![entry.clone(), source.clone()],
        views: vec![None, Some(view.clone())],
    };
    let kept = entry.at_raise_edge_facts(&collector, Some(&typer), &mut t);
    assert_eq!(
        kept.indexed_narrowing(ChainReceiverKind::Ivar, "@h", &key),
        Some(string)
    );

    let entry_maybe = Scope::new(&t)
        .with_ivar("@h", t.untyped())
        .with_indexed_narrowing(ChainReceiverKind::Ivar, "@h", &key, maybe);
    let source_maybe = entry_maybe.with_indexed_narrowing(ChainReceiverKind::Ivar, "@h", &key, string);
    let collector = Collector {
        frame: std::collections::HashMap::from([(NodeId(1), Some(view))]),
        entry: entry_maybe.clone(),
        scopes: vec![entry_maybe.clone(), source_maybe],
        views: vec![None, None],
    };
    let dropped = entry_maybe.at_raise_edge_facts(&collector, Some(&typer), &mut t);
    assert_eq!(
        dropped.indexed_narrowing(ChainReceiverKind::Ivar, "@h", &key),
        None
    );
}
