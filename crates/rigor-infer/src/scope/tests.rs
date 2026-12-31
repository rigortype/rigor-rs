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