use super::*;

/// Upstream #540's census, rendered as `prefix|receiver|path?|method`.
fn census(src: &str) -> Vec<String> {
    let result = crate::parse(src.as_bytes());
    lower(&result)
        .const_mutations()
        .iter()
        .map(|m| {
            format!(
                "{}|{}|{}|{}",
                m.prefix.join("::"),
                m.receiver,
                m.receiver_is_path,
                m.method.clone().unwrap_or_else(|| "*".into())
            )
        })
        .collect()
}

#[test]
fn const_write_hash_literal_preserves_bignum_key_and_value() {
    // rigor-rs#1094 — a Bignum hash key/value survives the typed const-write
    // census with its canonical signed decimal spelling.
    let ast = lower(&crate::parse(
        b"C = { 0x10000000000000000 => -18446744073709551616 }\n",
    ));
    let write = ast
        .const_writes()
        .iter()
        .find(|w| w.name == "C")
        .expect("C write");
    let Some(ConstWriteLiteral::Hash(members)) = write.literal.as_ref() else {
        panic!("expected a hash literal, got {:?}", write.literal);
    };
    assert_eq!(
        members,
        &[(
            ConstWriteHashKey::BigInt("18446744073709551616".to_string()),
            ConstWriteLiteral::BigInt("-18446744073709551616".to_string()),
        )]
    );
}

#[test]
fn const_mutation_census_records_the_three_mutating_shapes() {
    // The `Index{Or,And,Operator}Write` family has no owned arena variant —
    // it is the whole reason the census lives in the lowering.
    assert_eq!(census("C[0] ||= 1\n"), ["|C|false|*"]);
    assert_eq!(census("C[0] &&= 1\n"), ["|C|false|*"]);
    assert_eq!(census("C[0] += 1\n"), ["|C|false|*"]);
    // Prism's `attribute_write?` — the method name is irrelevant.
    assert_eq!(census("C[0] = 1\n"), ["|C|false|*"]);
    assert_eq!(census("C.x = 1\n"), ["|C|false|*"]);
    // A plain send carries its NAME; `rigor-infer` applies the mutator tables.
    assert_eq!(census("C.push(1)\n"), ["|C|false|push"]);
    assert_eq!(census("C.each { |x| x }\n"), ["|C|false|each"]);
    // A receiver that is not a constant, or not statically nameable, is out.
    assert!(census("x[0] = 1\n").is_empty());
    assert!(census("@x[0] = 1\n").is_empty());
    assert!(census("expr::Bar[0] = 1\n").is_empty());
    assert!(census("C\n").is_empty());
}

#[test]
fn const_mutation_census_records_element_steps() {
    use super::element_mutation::ConstElementStep as S;
    let steps = |src: &str| -> Option<Vec<ConstElementStep>> {
        let ast = lower(&crate::parse(src.as_bytes()));
        let m = ast
            .const_mutations()
            .iter()
            .find(|m| m.method.as_deref().is_none_or(crate::mutators::is_shape_mutator))?
            .clone();
        Some(m.element_steps.unwrap_or_default())
    };
    assert_eq!(steps("S[0] << \"b\"\n"), Some(vec![S::Index(0)]));
    assert_eq!(steps("W[0][0] = 2\n"), Some(vec![S::Index(0)]));
    assert_eq!(steps("W[0][0] << 2\n"), Some(vec![S::Index(0), S::Index(0)]));
    assert_eq!(steps("H[:a] << \"y\"\n"), Some(vec![S::Sym("a".into())]));
    assert_eq!(steps("H[\"a\"] << \"y\"\n"), Some(vec![S::Str("a".into())]));
    assert_eq!(steps("H.fetch(:a).upcase!\n"), Some(vec![S::Sym("a".into())]));
    assert_eq!(steps("H.fetch(:a, nil).upcase!\n"), Some(vec![S::Sym("a".into())]));
    assert_eq!(steps("H.dig(:a, 0) << 1\n"), Some(vec![S::Sym("a".into()), S::Index(0)]));
    assert_eq!(steps("S.first << \"b\"\n"), Some(vec![S::First]));
    assert_eq!(steps("S.last << \"b\"\n"), Some(vec![S::Last]));
    assert_eq!(steps("S.at(0) << \"b\"\n"), Some(vec![S::Index(0)]));
    assert_eq!(steps("S[-1] << \"b\"\n"), Some(vec![S::Index(-1)]));
    assert_eq!(steps("S[k] << \"b\"\n"), Some(vec![S::All]));
    assert_eq!(
        steps("S[100000000000000000000] << \"b\"\n"),
        Some(vec![S::BigInt("100000000000000000000".into())])
    );
    assert_eq!(steps("(S[0]) << \"b\"\n"), Some(vec![S::Index(0)]));
    // Not element paths: wrong arity, unknown reader, a receiver that is not
    // a constant after the chain, and a whole-name mutation.
    assert!(steps("S[0, 1] << \"b\"\n").is_none());
    assert!(steps("S.first(1) << \"b\"\n").is_none());
    assert!(steps("S.dig << \"b\"\n").is_none());
    assert!(steps("S.fetch(1, 2, 3) << \"b\"\n").is_none());
    assert!(steps("S[0].foo << \"b\"\n").is_none());
    assert_eq!(steps("S << \"b\"\n"), Some(Vec::new()));
}

#[test]
fn const_mutation_census_tracks_only_the_lexical_prefix() {
    // Scope-INSENSITIVE below the class/module level: a method body, a block
    // and the top level all record the same prefix.
    assert_eq!(
        census("module A\n  module B\n    def m\n      [1].each { C[0] = 1 }\n    end\n  end\nend\n"),
        ["A::B|C|false|*"]
    );
    // A `class A::B` header contributes ONE rendered segment.
    assert_eq!(census("class A::B\n  C[0] = 1\nend\n"), ["A::B|C|false|*"]);
    // A PATH receiver keeps the name as written and is flagged as a path.
    assert_eq!(census("Outer::T[0] = 1\n"), ["|Outer::T|true|*"]);
    assert_eq!(census("::Outer::T[0] = 1\n"), ["|Outer::T|true|*"]);
    // A named class is entered through its BODY only, so a mutation in the
    // SUPERCLASS expression is not recorded (the reference `return`s there).
    assert!(census("class K < D[C.push(1)]\nend\n").is_empty());
    // A class HEADER is rendered LENIENTLY, exactly as the reference's
    // `Source::ConstantPath.qualified_name` does: a dynamic base is dropped
    // and the trailing name still opens a prefix. (Only the mutated
    // RECEIVER uses the strict `qualified_name_or_nil` policy — see the
    // `expr::Bar[0] = 1` case above.)
    assert_eq!(census("class expr::K\n  C[0] = 1\nend\n"), ["K|C|false|*"]);
}

#[test]
fn lowers_assignment_and_call_with_precise_spans() {
    let src = b"s = \"Hello\"\ns.lenght\n";
    let result = crate::parse(src);
    let ast = lower(&result);

    // Find the single Call node and assert its method + message span maps
    // back to `lenght` in the source.
    let call = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::Call { method, message_span, .. } => {
                Some((method.clone(), *message_span))
            }
            _ => None,
        })
        .expect("expected a Call node");
    assert_eq!(call.0, "lenght");
    let (start, end) = call.1;
    assert_eq!(&src[start..end], b"lenght");
}

/// The first `MultiWrite`'s target tree in `src`.
fn multi_targets(src: &[u8]) -> MultiTargets {
    let result = crate::parse(src);
    let ast = lower(&result);
    ast.iter()
        .find_map(|(_, n)| match n {
            Node::MultiWrite { targets, .. } => Some(targets.clone()),
            _ => None,
        })
        .expect("expected a MultiWrite node")
}

#[test]
fn lowers_multi_write_targets_and_rhs() {
    let src = b"a, b = foo\n";
    let result = crate::parse(src);
    let ast = lower(&result);
    let (targets, value) = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::MultiWrite { targets, value, .. } => Some((targets.clone(), *value)),
            _ => None,
        })
        .expect("expected a MultiWrite node");
    let names: Vec<String> = targets.bound_names().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["a", "b"]);
    // The RHS is a fully lowered child, so calls inside it stay reachable.
    assert!(matches!(ast.get(value), Node::Call { method, .. } if method == "foo"));
    // Name spans point at the target tokens.
    let (_, span_a) = targets.bound_names()[0].clone();
    assert_eq!(&src[span_a.0..span_a.1], b"a");
}

#[test]
fn lowers_nested_splat_and_ignorable_multi_targets() {
    // `a, (b, c), *r, @d = xs` — nested group, splat, and an ivar target
    // that binds no local but must hold its position.
    let t = multi_targets(b"a, (b, c), *r, @d = xs\n");
    let names: Vec<String> = t.bound_names().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["a", "b", "c", "r"]);
    assert!(matches!(t.lefts[1], MultiTarget::Nested(_)), "the `(b, c)` group");
    assert!(matches!(t.rest.as_deref(), Some(MultiTarget::Local { .. })), "the `*r` splat");
    assert!(matches!(t.rights[0], MultiTarget::Ivar { .. }), "the `@d` ivar target");
}

#[test]
fn lowers_expressions_embedded_in_ignorable_multi_targets() {
    // `item[3], item[5] = info` binds no local, but READS `item` twice —
    // those reads must reach the arena or `flow.dead-assignment` falsely
    // flags an earlier `item = …` (netrc 0.11.0 `Netrc#[]=`).
    let src = b"item = fetch\nitem[3], item[5] = info\n";
    let result = crate::parse(src);
    let ast = lower(&result);
    let reads = ast
        .iter()
        .filter(|(_, n)| matches!(n, Node::LocalVariableRead { name, .. } if name == "item"))
        .count();
    assert_eq!(reads, 2, "both `item` receivers must be lowered");
    let exprs = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::MultiWrite { target_exprs, .. } => Some(target_exprs.len()),
            _ => None,
        })
        .expect("expected a MultiWrite node");
    assert_eq!(exprs, 2);
}

#[test]
fn lowers_anonymous_and_implicit_rest_as_present_but_ignored() {
    let t = multi_targets(b"a, *, z = xs\n");
    assert!(t.bound_names().iter().all(|(n, _)| n != "*"));
    assert!(matches!(t.rest.as_deref(), Some(MultiTarget::Ignored { .. })));
    // `a, = xs` — Prism records an ImplicitRestNode; presence still matters.
    let t = multi_targets(b"a, = xs\n");
    assert!(t.rest.is_some(), "an implicit rest is a PRESENT rest slot");
    assert!(matches!(t.rest.as_deref(), Some(MultiTarget::Ignored { .. })));
}

#[test]
fn lowers_local_write_and_string_literal() {
    let src = b"s = \"Hello\"\n";
    let result = crate::parse(src);
    let ast = lower(&result);

    let has_write = ast.iter().any(|(_, n)| {
        matches!(n, Node::LocalVariableWrite { name, .. } if name == "s")
    });
    let has_str = ast.iter().any(|(_, n)| {
        matches!(n, Node::StringLit { value, .. } if value == "Hello")
    });
    assert!(has_write, "expected a LocalVariableWrite for `s`");
    assert!(has_str, "expected a StringLit \"Hello\"");
}

#[test]
fn lowers_operator_and_or_writes_to_op_write_variant() {
    // `x += 1`, `y ||= 2`, `z &&= w` all lower to LocalVariableOpWrite with
    // their target name preserved (so the dead-assignment walk sees the
    // implicit read). Each must lower its assigned value for reachability.
    for (src, name) in [
        (&b"x = 0\nx += 1\n"[..], "x"),
        (&b"y = 0\ny ||= 2\n"[..], "y"),
        (&b"z = 0\nz &&= 3\n"[..], "z"),
    ] {
        let ast = lower(&crate::parse(src));
        let found = ast.iter().any(|(_, n)| {
            matches!(n, Node::LocalVariableOpWrite { name: nm, .. } if nm == name)
        });
        assert!(found, "expected LocalVariableOpWrite for `{name}` in {src:?}");
    }
}

#[test]
fn lowers_index_compound_writes_to_index_write_variant() {
    // `h[:a] ||= 1`, `h[:a] &&= 1`, `h[:a] += 1` all lower to `IndexWrite`
    // with the receiver, the index arguments and the stored value as
    // children — the `[]=` store the reference's `IndexWriteWidening` widens
    // on (`index_write_widening.rb`, upstream #560). NOT a `Call`, so the
    // synthesized `[]`/`[]=` never reach the `call.*` rules.
    for src in [
        &b"h[:a] ||= 1\n"[..],
        &b"h[:a] &&= 1\n"[..],
        &b"h[:a] += 1\n"[..],
        &b"h[:a, :b] -= 1\n"[..],
    ] {
        let ast = lower(&crate::parse(src));
        let found = ast.iter().any(|(_, n)| {
            matches!(n, Node::IndexWrite { receiver: Some(_), indices, .. } if !indices.is_empty())
        });
        assert!(found, "expected IndexWrite in {src:?}");
    }
    // The operands are fully lowered children — a call in the value stays
    // reachable exactly as it did under the recovered carrier.
    let ast = lower(&crate::parse(b"h[:a] ||= foo\n"));
    assert!(ast.iter().any(|(_, n)| {
        matches!(n, Node::Call { method, .. } if method == "foo")
    }));
    // A plain `h[:a] = 1` stays a `[]=` `Call`.
    let ast = lower(&crate::parse(b"h[:a] = 1\n"));
    assert!(ast.iter().any(|(_, n)| {
        matches!(n, Node::Call { method, .. } if method == "[]=")
    }));
    assert!(!ast.iter().any(|(_, n)| matches!(n, Node::IndexWrite { .. })));
}

#[test]
fn reads_local_within_finds_reads_inside_a_span_only() {
    let src = b"s = 1\n\"abc\"[s]\n\"abc\"[0]\n";
    let ast = lower(&crate::parse(src));
    let span_of = |needle: &[u8]| {
        let lo = src.windows(needle.len()).position(|w| w == needle).unwrap();
        (lo, lo + needle.len())
    };
    assert!(ast.reads_local_within(span_of(b"\"abc\"[s]")));
    assert!(!ast.reads_local_within(span_of(b"\"abc\"[0]")));
    assert!(!ast.reads_local_within(span_of(b"s = 1")));
}

/// rigor-rs#151: a `for` index carries the local names it binds, each
/// keyed inside the loop's span; a non-local index binds nothing.
#[test]
fn for_index_names_are_carried_on_the_loop() {
    let src = b"for w in xs; end\nfor a, (b, *c) in xs; end\nfor @i in xs; end\nfor A in xs; end\nwhile x; end\n";
    let ast = lower(&crate::parse(src));
    let loops: Vec<Vec<String>> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Loop { index, span, .. } => {
                assert!(index.iter().all(|(_, s)| span.0 <= s.0 && s.1 <= span.1));
                Some(index.iter().map(|(n, _)| n.clone()).collect())
            }
            _ => None,
        })
        .collect();
    let expect: Vec<Vec<String>> = vec![
        vec!["w".into()],
        vec!["a".into(), "b".into(), "c".into()],
        vec![],
        vec![],
        vec![],
    ];
    assert_eq!(loops, expect);
}

/// rigor-rs#134: an `h[k]` multi-assign target stores through `[]=` on `h` —
/// it binds no local, keeps its position in the tuple decomposition, and
/// reports its receiver locals for widening.
#[test]
fn multi_write_index_targets_report_their_receiver_writes() {
    // `h` must be a LOCAL for the receiver read — `h = {}` first, else Prism
    // parses the bare `h` as a method call and it names no local.
    let t = multi_targets(b"h = {}\nh[:a], z = 1, 2\n");
    let names: Vec<String> = t.bound_names().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["z"], "the index target binds no local");
    assert!(matches!(t.lefts[0], MultiTarget::Index { .. }));
    let writes: Vec<String> = t
        .index_writes()
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    assert_eq!(writes, ["h"]);
}

#[test]
fn nested_and_splatted_index_targets_keep_their_writes() {
    let t = multi_targets(b"h = {}\ns = []\n(h[:a], q), *s[0] = xs\n");
    let names: Vec<String> = t.bound_names().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["q"]);
    let writes: Vec<String> = t
        .index_writes()
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    assert_eq!(writes, ["h", "s"], "nested and splatted receivers, in source order");
}

#[test]
fn index_target_receivers_walk_branching_expressions() {
    // `(c ? a : b)[:k]` mutates whichever local the ternary selects — the
    // local half of the reference's `ReceiverAlias.mutated_reads`.
    let t = multi_targets(b"a = {}\nb = {}\n(c ? a : b)[:k], z = 1, 2\n");
    let writes: Vec<String> = t
        .index_writes()
        .into_iter()
        .map(|(n, _, _)| n)
        .collect();
    assert_eq!(writes, ["a", "b"]);
    // A direct sigilled receiver names its sigilled slot (`@h[:k] = v`
    // widens `@h` exactly as a local receiver does); the target still binds
    // no local.
    let t = multi_targets(b"@h[:k], z = 1, 2\n");
    assert_eq!(t.index_writes().len(), 1);
    assert_eq!(t.index_writes()[0].0, "@h");
    assert!(matches!(t.lefts[0], MultiTarget::Index { .. }));
}

/// rigor-rs#342: an index target's `[]=` store carries the slot key it
/// invalidates (`IndexedNarrowing.invalidate_indexed_write` — run by
/// `widen_index_target` for the multi-assign / `for` / `rescue` forms): a
/// bare-local receiver with a literal FIRST index argument, else `None` —
/// `stable_receiver` keys on the node kind, so a write / paren / branching
/// receiver declines even though it names a local.
#[test]
fn index_targets_carry_their_drop_key() {
    let keys = |src: &[u8]| -> Vec<(String, Option<IndexTargetKey>)> {
        multi_targets(src)
            .index_writes()
            .into_iter()
            .map(|(n, _, k)| (n, k))
            .collect()
    };
    assert_eq!(
        keys(b"h = {}\nh[:a], z = 1, 2\n"),
        [("h".to_string(), Some(IndexTargetKey::Sym("a".to_string())))]
    );
    assert_eq!(
        keys(b"h = {}\nh[\"k\"], z = 1, 2\n"),
        [("h".to_string(), Some(IndexTargetKey::Str("k".to_string())))]
    );
    assert_eq!(
        keys(b"h = {}\nh[3], z = 1, 2\n"),
        [("h".to_string(), Some(IndexTargetKey::Int(3)))]
    );
    // `invalidate_indexed_write` reads `arguments.first` — `h[:a, :b]`
    // still drops `(h, :a)`.
    assert_eq!(
        keys(b"h = {}\nh[:a, :b], z = 1, 2\n"),
        [("h".to_string(), Some(IndexTargetKey::Sym("a".to_string())))]
    );
    // A splatted index target keeps the key too.
    assert_eq!(
        keys(b"s = []\nz, *s[0] = 1, 2\n"),
        [("s".to_string(), Some(IndexTargetKey::Int(0)))]
    );
    // A non-literal key and a non-bare receiver both decline — the record
    // survives on the oracle too.
    assert_eq!(
        keys(b"h = {}\nk = :a\nh[k], z = 1, 2\n"),
        [("h".to_string(), None)]
    );
    assert_eq!(
        keys(b"a = {}\nb = {}\n(c ? a : b)[:k], z = 1, 2\n"),
        [("a".to_string(), None), ("b".to_string(), None)]
    );
    assert_eq!(
        keys(b"h = {}\n(buf = h)[:a], z = 1, 2\n"),
        [("buf".to_string(), None)]
    );
    assert_eq!(
        keys(b"h = {}\n(h)[:a], z = 1, 2\n"),
        [("h".to_string(), None)]
    );
}

/// rigor-rs#134: a `for` index target's `[]=` store rides the loop's
/// `index_writes` — the whole index (`for h[:a] in xs`), a multi-target slot
/// (`for w, p[:k] in ys`) and a bare splat index (`for *s[0] in zs`).
#[test]
fn for_index_targets_report_their_receiver_writes() {
    let src = b"h = {}\np = {}\ns = []\nfor h[:a] in xs; end\nfor w, p[:k] in ys; end\nfor *s[0] in zs; end\nfor q in qs; end\n";
    let ast = lower(&crate::parse(src));
    let loops: Vec<(Vec<String>, Vec<String>)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Loop { index, index_writes, span, .. } => {
                assert!(index_writes
                    .iter()
                    .all(|(_, s, _)| span.0 <= s.0 && s.1 <= span.1));
                Some((
                    index.iter().map(|(n, _)| n.clone()).collect(),
                    index_writes.iter().map(|(n, _, _)| n.clone()).collect(),
                ))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        loops,
        vec![
            (vec![], vec!["h".into()]),
            (vec!["w".into()], vec!["p".into()]),
            (vec![], vec!["s".into()]),
            (vec!["q".into()], vec![]),
        ]
    );
}

/// rigor-rs#134: `rescue => h[:e]` stores the exception through `[]=` on `h`;
/// a local `rescue => e` binds a name and reports no index write.
#[test]
fn rescue_index_reference_reports_its_receiver_writes() {
    let src = b"h = {}\nbegin; foo; rescue => h[:e]; end\nbegin; foo; rescue => e; end\n";
    let ast = lower(&crate::parse(src));
    let seen: Vec<(Option<String>, Vec<String>)> = ast
        .iter()
        .flat_map(|(_, n)| match n {
            Node::BeginRescue { clauses, .. } => clauses.clone(),
            _ => Vec::new(),
        })
        .map(|c| {
            (
                c.bound_name.clone(),
                c.index_writes.iter().map(|(n, _, _)| n.clone()).collect(),
            )
        })
        .collect();
    assert_eq!(seen, vec![(None, vec!["h".into()]), (Some("e".into()), vec![])]);
}

/// rigor-rs#312 / rigor-rs#325: a compound index write (`h[k] op= v`) under
/// an unhandled wrapper is recovered WHOLE — lowered to `Node::IndexWrite`,
/// receiver / indices / value all in the arena — wherever its scope effects
/// can reach the enclosing environment:
///
/// - a scope-JOINED position (a `rescue` arm, an `&&`/`||` right operand, an
///   `if`/`case` branch, a `begin … rescue`, a crossed closure body): the
///   reference keeps the `[]=` widening but the join intersects away its
///   `h[k] -> stored` slot narrowing (`Scope#join`), so the write lowers
///   `operand: false` — a conditional `[]=` mutation, nothing more.
/// - an operand-transparent position (a splat argument, a `return` operand,
///   a container element, a predicate, `&&`'s left operand, a bare `begin`):
///   the reference keeps BOTH — the `[]=` widening and the indexed stored
///   value (`eval_index_or_write` → `Scope#with_indexed_narrowing`,
///   rigor-rs#325) — so the write lowers `operand: true` and the flow
///   machinery records the slot fact without widening the receiver's
///   literal shape.
///
/// Only a position whose scope effects die entirely — a never-evaluated
/// operand (`defined?`, `super`/`yield`/`BEGIN`/`END`), a terminated or
/// shape-narrowed arm, a fresh local scope (`def`/`class`/`module`), or a
/// multi-write target's embedded exprs — descends the write's operands
/// with no `IndexWrite` at all.
#[test]
fn compound_index_write_recovers_whole_only_in_joined_positions() {
    let index_writes = |src: &[u8]| -> Vec<(String, bool)> {
        let ast = lower(&crate::parse(src));
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::IndexWrite {
                    receiver: Some(r),
                    operand,
                    ..
                } => match ast.get(*r) {
                    Node::LocalVariableRead { name, .. } => {
                        Some((name.clone(), *operand))
                    }
                    _ => Some(("<nonlocal>".to_string(), *operand)),
                },
                _ => None,
            })
            .collect()
    };
    // Joined positions: the write lowers whole (`operand: false`), so its
    // `[]=` mutation can widen `h` exactly where the oracle's scope join
    // erased the narrowing.
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (h[:a] ||= 1)\n"),
        [("h".to_string(), false)],
        "rescue-modifier arm"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = (h[:a] ||= 1) rescue nil\n"),
        [("h".to_string(), false)],
        "rescue-modifier expression"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (h[:a] &&= 1)\n"),
        [("h".to_string(), false)],
        "IndexAndWriteNode"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (h[:a] += 1)\n"),
        [("h".to_string(), false)],
        "IndexOperatorWriteNode"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (begin; h[:a] ||= 1; rescue; nil; end)\n"),
        [("h".to_string(), false)],
        "begin … rescue clause"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (c && (h[:a] ||= 1))\n"),
        [("h".to_string(), false)],
        "&& right operand"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue -> { h[:a] ||= 1 }\n"),
        [("h".to_string(), false)],
        "crossed lambda body"
    );
    // Nested propagation: the `puts` call is the joined carrier's child and
    // ITS recovery must still see the splat as joined.
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue puts(*[h[:a] ||= 1])\n"),
        [("h".to_string(), false)],
        "nested carrier inherits the join"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (if c then h[:a] ||= 1 else nil end)\n"),
        [("h".to_string(), false)],
        "if branch join"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (case v; when 1 then h[:a] ||= 1; else nil; end)\n"),
        [("h".to_string(), false)],
        "case arm join (two live arms)"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (begin; nil; rescue; h[:a] ||= 1; end)\n"),
        [("h".to_string(), false)],
        "live rescue clause"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (begin; nil; rescue; nil; else h[:a] ||= 1; end)\n"),
        [("h".to_string(), false)],
        "begin else folds into the primary join"
    );
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue (while c; h[:a] ||= 1; end)\n"),
        [("h".to_string(), false)],
        "loop body"
    );
    // Transparent positions (rigor-rs#325): the write evaluates inline, so
    // it lowers `operand: true` — the flow machinery records the stored
    // `(h, k)` slot fact WITHOUT widening `h`'s literal shape.
    for src in [
        &b"h = {}\nputs(*[h[:a] ||= 1])\n"[..],                       // splat argument
        &b"h = {}\nx = *[h[:a] ||= 1]\n"[..],                        // splat value
        &b"h = {}\n@i ||= (h[:a] ||= 1)\n"[..],                      // non-local target operand
        &b"h = {}\nputs(*[if h[:a] ||= 1 then 1 else 2 end])\n"[..], // if predicate
        &b"h = {}\nputs(*[(h[:a] ||= 1) && c])\n"[..],               // && left operand
        &b"h = {}\nputs(*[case h[:a] ||= 1 when 1 then 2 end])\n"[..], // case subject
        &b"h = {}\nputs(*[h[:a] ||= 1 => Integer])\n"[..],           // => pattern subject
        &b"h = {}\nputs(*[begin h[:a] ||= 1 end])\n"[..],            // bare begin (no join)
        // `ensure` threads straight-line onto the exit scope — its effects
        // never pass a join, so the slot fact lives.
        &b"h = {}\nputs(*[begin; nil; rescue; nil; ensure; h[:a] ||= 1; end])\n"[..],
        // A sole surviving `case` arm returns its scope unjoined.
        &b"h = {}\nputs(*[case v; when 1 then raise \"e\"; else h[:a] ||= 1; end])\n"[..],
        // An exiting rescue-modifier arm keeps the expression scope
        // unjoined — the write's slot fact survives.
        &b"h = {}\nx = ((h[:a] ||= 1) rescue raise(\"e\"))\n"[..],
        // `begin…rescue` with every arm terminating keeps the primary scope
        // unjoined (`live_rescues.empty?`).
        &b"h = {}\nputs(*[begin; h[:a] ||= 1; rescue; raise \"e\"; end])\n"[..],
        // Constant-folded predicates evaluate only the live branch
        // (`branch_certainty` / `live_branch_for_if`).
        &b"h = {}\nputs(*[if true then h[:a] ||= 1 else 2 end])\n"[..],
        &b"h = {}\nputs(*[if false then 2 else h[:a] ||= 1 end])\n"[..],
        &b"h = {}\nputs(*[true ? (h[:a] ||= 1) : 2])\n"[..],
    ] {
        assert_eq!(
            index_writes(src),
            [("h".to_string(), true)],
            "{src:?}"
        );
    }
    // Never-evaluated, blocked or fresh-scope positions: descend — no
    // `IndexWrite`, no widening, no slot fact.
    for src in [
        &b"h = {}\ndefined?(h[:a] ||= 1)\n"[..],                     // never evaluated
        // a crossed `def` opens a fresh scope — the write inside mutates an
        // INNER local and must not widen the same-named outer one.
        &b"h = {}\nx = foo rescue (def n\n  h[:a] ||= 1\nend)\n"[..],
        // `when` conditions and `in` patterns/guards are shape-narrowed,
        // never scope-evaluated — the write inside contributes nothing.
        &b"h = {}\nputs(*[case v when h[:a] ||= 1 then nil end])\n"[..],
        &b"h = {}\nputs(*[case v when 1, h[:a] ||= 1 then nil end])\n"[..],
        &b"h = {}\nx = foo rescue (case v; in x if h[:a] ||= 1 then nil; end)\n"[..],
        // `super`/`yield`/`BEGIN`/`END` operands never evaluate — the
        // write's scope effects die entirely.
        &b"h = {}\nx = foo rescue super(h[:a] ||= 1)\n"[..],
        &b"h = {}\nx = foo rescue yield(h[:a] ||= 1)\n"[..],
        &b"h = {}\nx = foo rescue (END { h[:a] ||= 1 })\n"[..],
        // A multi-write target's embedded exprs are typed without scope
        // effects — never joined.
        &b"h = {}\nx = foo rescue (a, b[h[:a] ||= 1] = xs)\n"[..],
        // A terminating `&&`/`||` right operand's scope is DISCARDED — no
        // join member ever sees the write.
        &b"h = {}\nputs(*[c && (h[:a] ||= 1; raise \"e\")])\n"[..],
        &b"h = {}\nputs(*[c || (h[:a] ||= 1; raise \"e\")])\n"[..],
        &b"h = {}\nx = foo rescue (c && (h[:a] ||= 1; raise \"e\"))\n"[..],
        // A terminated then-arm with no else drops its scope (`eval_if`
        // returns the falsey edge).
        &b"h = {}\nx = foo rescue (if c then h[:a] ||= 1; raise \"e\" end)\n"[..],
        // A terminated `case` arm drops its scope; a sole survivor returns
        // unjoined.
        &b"h = {}\nx = foo rescue (case v; when 1 then h[:a] ||= 1; raise \"e\"; else nil; end)\n"[..],
        // An exiting rescue-modifier arm's own scope is discarded — the
        // write inside it goes with it.
        &b"h = {}\nx = foo rescue (h[:a] ||= 1; raise \"e\")\n"[..],
        // A dead rescue arm among live ones contributes nothing.
        &b"h = {}\nputs(*[begin; nil; rescue TypeError; h[:a] ||= 1; raise \"e\"; rescue; nil; end])\n"[..],
    ] {
        assert_eq!(index_writes(src), Vec::<(String, bool)>::new(), "{src:?}");
    }
    // The transparent descent still keeps the operand READS reachable —
    // `h` is recovered as a local read in every one of those cases.
    let reads = |src: &[u8]| -> usize {
        lower(&crate::parse(src))
            .iter()
            .filter(|(_, n)| matches!(n, Node::LocalVariableRead { name, .. } if name == "h"))
            .count()
    };
    assert!(reads(b"h = {}\nputs(*[h[:a] ||= 1])\n") >= 1);
}

/// rigor-rs#343: a compound ATTRIBUTE write (`h.attr ||= v` / `&&=` /
/// `op=`) lowers to `Node::AttrWrite` — receiver, `read_name` (the
/// getter), `write_name` (the `attr=` setter `widen_attribute_write`
/// widens on), compound form, `safe_nav`, `evaluated` — never to a
/// `Node::Call` (a synthesized `attr`/`attr=` dispatch would mint
/// `call.*` diagnostics the oracle never emits).
#[test]
fn compound_attr_write_lowers_owned() {
    let writes = |src: &[u8]| -> Vec<(String, String, String, bool, bool)> {
        let ast = lower(&crate::parse(src));
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::AttrWrite {
                    receiver: Some(r),
                    read_name,
                    write_name,
                    safe_nav,
                    evaluated,
                    ..
                } => Some((
                    match ast.get(*r) {
                        Node::LocalVariableRead { name, .. } => name.clone(),
                        _ => "<nonlocal>".to_string(),
                    },
                    read_name.clone(),
                    write_name.clone(),
                    *safe_nav,
                    *evaluated,
                )),
                _ => None,
            })
            .collect()
    };
    // `||=`, `&&=`, `op=` all own-lower, keeping getter vs writer apart.
    for (src, read, write) in [
        (&b"h = {}
h.default ||= 0\n"[..], "default", "default="),
        (&b"h = {}
h.default &&= 0\n"[..], "default", "default="),
        (&b"h = {}
h.default += 0\n"[..], "default", "default="),
        (&b"h = {}
h.name ||= \"s\"\n"[..], "name", "name="),
    ] {
        assert_eq!(
            writes(src),
            [("h".to_string(), read.to_string(), write.to_string(), false, true)],
            "{src:?}"
        );
    }
    // `&.` threads the safe-navigation flag.
    assert_eq!(
        writes(b"h = {}\nh&.default ||= 0\n"),
        [("h".to_string(), "default".to_string(), "default=".to_string(), true, true)],
        "safe-nav write"
    );
    // Positions the reference EVALUATES (measured silent — the writer's
    // `widen_attribute_write` lands): straight-line and every
    // `sub_eval`'d position — write RHS, `&&`/`||` operands, `if`/`case`
    // arms (operand-position or not), predicates, loop bodies, rescue
    // arms, `ensure`, parenthesised statements. `when`/`in`
    // conditions are NOT evaluated — `case_when_scopes` shape-narrows
    // them without `sub_eval` (rigor-rs#362).
    for src in [
        &b"h = {}
x = h.default ||= 0\n"[..],
        &b"h = {}
x = (h && (h.default ||= 0))\n"[..],
        &b"h = {}
x = (h.default ||= 0) && 1\n"[..],
        &b"h = {}
x = (h.default ||= 0) || 1\n"[..],
        &b"h = {}
if h; h.default ||= 0; end\n"[..],
        &b"h = {}
x = (if h; h.default ||= 0; end)\n"[..],
        &b"h = {}
unless h.nil?; h.default ||= 0; end\n"[..],
        &b"h = {}
case 1; when 1; h.default ||= 0; end\n"[..],
        &b"h = {}
if h.default ||= 0; end\n"[..],
        &b"h = {}
while h.default ||= 0; end\n"[..],
        &b"h = {}
while h[:b]; h.default ||= 0; end\n"[..],
        &b"h = {}
for i in [1]; h.default ||= 0; end\n"[..],
        &b"h = {}
begin; h.default ||= 0; rescue; end\n"[..],
        &b"h = {}
begin; nil; rescue; h.default ||= 0; end\n"[..],
        &b"h = {}
begin; nil; ensure; h.default ||= 0; end\n"[..],
        &b"h = {}
x = (h.default ||= 0; 1)\n"[..],
        &b"h = {}
x = (h.default ||= 0; 1) if h\n"[..],
    ] {
        assert_eq!(
            writes(src),
            [("h".to_string(), "default".to_string(), "default=".to_string(), false, true)],
            "{src:?}"
        );
    }
    // Pure `type_of` operand positions and deferred/suppressed scopes —
    // `eval_attribute_compound_write` never runs there, so the write's
    // scope effect cannot land: `evaluated` is `false` (the oracle keeps
    // the `h[k]` narrowing in every one of these).
    for src in [
        &b"h = {}
puts(h.default ||= 0)\n"[..],              // call argument
        &b"h = {}
x = (h.default ||= 0).class\n"[..],        // call receiver
        &b"h = {}
puts(*[h.default ||= 0])\n"[..],           // splat
        &b"h = {}
x = [h.default ||= 0]\n"[..],              // array element
        &b"h = {}
x = {b: h.default ||= 0}\n"[..],           // hash value
        &b"h = {}
x = \"#{h.default ||= 0}\"\n"[..],         // interpolation
        &b"h = {}
x = (h.default ||= 0)..9\n"[..],           // range bound
        &b"h = {}
def m; return h.default ||= 0; end\n"[..], // return operand
        &b"h = {}
x = (h.default ||= 0) rescue nil\n"[..],   // rescue modifier
        &b"h = {}
case h; in {a: x} if (h.default ||= 0); end\n"[..], // in-pattern guard
        &b"h = {}
case h; when h.default ||= 0; end\n"[..],          // when condition (rigor-rs#362)
        &b"h = {}
x = h.default ||= 0, h[:a]\n"[..],        // multi-assign RHS is a `type_of` operand
        &b"h = {}
x = defined?(h.default ||= 0)\n"[..],      // never evaluated
        &b"h = {}
[1].each { h.default ||= 0 }\n"[..],       // deferred block body
        &b"h = {}
l = -> { h.default ||= 0 }\n"[..],         // lambda body
        &b"h = {}
[1].map { |i| h.default ||= 0 }\n"[..],    // block-local body
    ] {
        let ws = writes(src);
        assert!(
            ws.iter().all(|(.., ev)| !ev),
            "expected evaluated=false in {src:?}, got {ws:?}"
        );
        assert!(!ws.is_empty(), "expected AttrWrite in {src:?}");
    }
    // A write nested inside another's `type_of` operand is typed, never
    // evaluated — the outer `default=` still is.
    assert_eq!(
        writes(b"h = {}\nh.default ||= (h.x ||= 1)\n"),
        [
            ("h".to_string(), "x".to_string(), "x=".to_string(), false, false),
            ("h".to_string(), "default".to_string(), "default=".to_string(), false, true),
        ],
        "nested in the write's own RHS"
    );
}

/// rigor-rs#361: `OperandEffects.any?` gates every typed-operand ELEMENT
/// (`thread_operand`, `statement_evaluator.rb:2509-2535`) — an operand whose
/// subtree carries an effect that outlives it is `evaluate`d, not `type_of`'d,
/// so a compound attribute write inside still lands its
/// `widen_attribute_write`. The write itself is not an effect (`Call*WriteNode`s
/// are excluded), but a LOCAL write whose `depth` reaches the operand's own
/// scope, an ivar/cvar/gvar write, a compound index write (`[]=` widens its
/// receiver) or a `SHAPE_MUTATORS` call on an outliving receiver gates the
/// element back in — `puts(h.default ||= (y = 1))` is silent on the oracle
/// while `puts(h.default ||= 0)` keeps the `h[:k]` narrowing.
#[test]
fn operand_effects_gate_keeps_outliving_writes_evaluated() {
    let evaluated = |src: &[u8]| -> Vec<bool> {
        lower(&crate::parse(src))
            .iter()
            .filter_map(|(_, n)| match n {
                Node::AttrWrite { evaluated, .. } => Some(*evaluated),
                _ => None,
            })
            .collect()
    };
    // Effect-bearing operand elements — each subtree holds an outliving
    // effect, so the attr write inside EVALUATES (the oracle drops the
    // `h[:a]` narrowing in every one of these).
    for src in [
        // a local write (`y = 1` at the operand's own depth).
        &b"h = {}\nputs(h.default ||= (y = 1))\n"[..],
        // an ivar write always outlives the operand.
        &b"h = {}\nputs(h.default ||= (@x = 1))\n"[..],
        // a compound index write's `[]=` widens its receiver.
        &b"h = {}\ng = {}\nputs(h.default ||= (g[:b] ||= 1))\n"[..],
        // a `SHAPE_MUTATORS` call on a local receiver (`mutated_reads`).
        &b"h = {}\na = []\nputs(h.default ||= (a << 1))\n"[..],
        // …rooted through an element read (`element_read_path`).
        &b"h = {}\na = [[0]]\nputs(h.default ||= (a[0] << 1))\n"[..],
        // splat contents, container elements, interpolation parts and
        // range bounds are gated the same way.
        &b"h = {}\nputs(*(h.default ||= (y = 1)))\n"[..],
        &b"h = {}\nx = [h.default ||= (y = 1)]\n"[..],
        &b"h = {}\nx = \"v#{h.default ||= (y = 1)}\"\n"[..],
        &b"h = {}\nx = (h.default ||= (y = 1))..9\n"[..],
        // a statement sequence whose tail binds.
        &b"h = {}\nputs(*(h.default ||= (z = 1; y = z)))\n"[..],
        // …and a call RECEIVER element is gated identically.
        &b"h = {}\nx = (h.default ||= (y = 1)).class\n"[..],
        // a write to an OUTER local inside a crossed block still
        // outlives the operand (`depth >= nesting`).
        &b"h = {}\nt = 0\nputs(h.default ||= [1].each { t = 1 })\n"[..],
    ] {
        let ws = evaluated(src);
        assert_eq!(ws, [true], "expected evaluated=true in {src:?}");
    }
    // Effects that do NOT outlive the operand leave the write `type_of`'d:
    // a local write bound INSIDE a crossed block/lambda (`depth <
    // nesting`), an opaque `def`/`class`/`module` body, an `it`/parameter
    // read root, or a position the reference never evaluates at all (a
    // `return` operand's discarded `jump_value_type` scope, an `in`
    // pattern).
    for src in [
        // `t` is bound inside the block — a block-local write does not
        // reach the operand's own scope.
        &b"h = {}\nputs(h.default ||= [1].each { t = 1 })\n"[..],
        &b"h = {}\nputs(h.default ||= (-> { y = 1 }))\n"[..],
        // `def` is opaque to the scan: its body's writes are its own.
        &b"h = {}\nputs(h.default ||= (def zz; y = 1; end))\n"[..],
        // a mutator on a call RESULT names no binding (`mutated_reads`
        // yields nothing for `foo()`).
        &b"h = {}\ndef foo; []; end\nputs(h.default ||= (foo() << 1))\n"[..],
        // `jump_value_type`'s scope is discarded outright — no gate
        // rescues a write under a `return` operand.
        &b"h = {}\ndef m; return (h.default ||= (y = 1)); end\n"[..],
        // `in` patterns are shape-narrowed only.
        &b"h = {}\ncase h; in {a: x} if (h.default ||= (y = 1)); end\n"[..],
    ] {
        let ws = evaluated(src);
        assert_eq!(ws, [false], "expected evaluated=false in {src:?}");
    }
    // The gate is per-ELEMENT, not per-write: the outer `default=` is
    // gated in by the `y = 1` under it, but the INNER `x=` sits in the
    // outer write's own `type_of` operand (dead) and stays unevaluated —
    // `widen_attribute_write` lands exactly once, on `default=`.
    assert_eq!(
        evaluated(b"h = {}\nputs(h.default ||= (h.x ||= (y = 1)))\n"),
        [false, true],
        "nested write inside the gated-in operand"
    );
}

/// rigor-rs#366: `closure_evaluated` is `evaluated` minus its
/// `closure_depth` clause — a compound attribute write inside a literal
/// block/lambda body still EVALUATES there (its `widen_attribute_write`
/// lands on the block's own scope, dropping the receiver's indexed
/// narrowings for later in-body reads) even though the effect never
/// reaches the enclosing scope. The typed/dead/suppressed gates apply
/// identically inside the body.
#[test]
fn closure_evaluated_marks_writes_the_innermost_body_evaluates() {
    let flags = |src: &[u8]| -> Vec<(bool, bool)> {
        lower(&crate::parse(src))
            .iter()
            .filter_map(|(_, n)| match n {
                Node::AttrWrite {
                    evaluated,
                    closure_evaluated,
                    ..
                } => Some((*evaluated, *closure_evaluated)),
                _ => None,
            })
            .collect()
    };
    // Statement position inside the block body — the body's own scope
    // evaluates it; the outer scope does not.
    assert_eq!(
        flags(b"h = {}\n[1].each { h.default ||= 0 }\n"),
        [(false, true)]
    );
    assert_eq!(
        flags(b"h = {}\n-> { h.default ||= 0 }\n"),
        [(false, true)]
    );
    // A write in a nested block belongs to the INNER body's scope.
    assert_eq!(
        flags(b"h = {}\n[1].each { [2].each { h.default ||= 0 } }\n"),
        [(false, true)]
    );
    // A typed operand without an outliving effect never evaluates — inside
    // the block just as outside it (`puts(h.default ||= 0)` keeps the
    // narrowing for a later in-body read).
    assert_eq!(
        flags(b"h = {}\n[1].each { puts(h.default ||= 0) }\n"),
        [(false, false)]
    );
    // …but an operand whose subtree carries an outliving effect gates the
    // write back to evaluated — inside the body's own scope.
    assert_eq!(
        flags(b"h = {}\n[1].each { puts(h.default ||= (y = 1)) }\n"),
        [(false, true)]
    );
    // Top-level positions evaluate outright — both flags agree.
    assert_eq!(flags(b"h = {}\nh.default ||= 0\n"), [(true, true)]);
    assert_eq!(
        flags(b"h = {}\nputs(h.default ||= (y = 1))\n"),
        [(true, true)]
    );
    assert_eq!(
        flags(b"h = {}\nputs(h.default ||= 0)\n"),
        [(false, false)]
    );
}

/// rigor-rs#312 round 2: an ITERATED body — `while`/`until`/`for`, an
/// invoked block/lambda — gives the reference a content-writeback text scan
/// (`loop_content_writeback`, `content_writeback_block_captures`) that lands
/// every compound index write in that text whatever wraps it, so the write
/// lowers whole even inside positions a plain statement would discard.
#[test]
fn iterated_bodies_recover_compound_writes_through_jumps_and_wrappers() {
    let index_writes = |src: &[u8]| -> Vec<String> {
        let ast = lower(&crate::parse(src));
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::IndexWrite {
                    receiver: Some(r), ..
                } => match ast.get(*r) {
                    Node::LocalVariableRead { name, .. } => Some(name.clone()),
                    _ => Some("<nonlocal>".to_string()),
                },
                _ => None,
            })
            .collect()
    };
    // The writeback scan is a TEXT scan of the body: every wrapped write in
    // it lands its `[]=` widening — under a splat, a terminated `if` arm, a
    // `next`/`break`/`redo`/`raise` arm, a `retry` rescue clause, `super`'s
    // never-evaluated operand, `BEGIN`/`END`, and a `when` condition.
    for src in [
        &b"h = {}\nputs(*[while c; h[:a] ||= 1 end])\n"[..],           // while body
        &b"h = {}\nputs(*[while c; h[:a] ||= 1; raise \"e\" end])\n"[..], // raise in body
        &b"h = {}\nputs(*[while c; h[:a] ||= 1; break end])\n"[..],    // break arm
        &b"h = {}\nputs(*[while c; h[:a] ||= 1; next end])\n"[..],     // next arm
        &b"h = {}\nputs(*[while c; if x then h[:a] ||= 1; raise \"e\" end end])\n"[..],
        &b"h = {}\nputs(*[while c; super(h[:a] ||= 1) end])\n"[..],    // text-seen super operand
        &b"h = {}\nputs(*[while c; BEGIN { h[:a] ||= 1 } end])\n"[..], // text-seen BEGIN
        &b"h = {}\nputs(*[while c; case v when h[:a] ||= 1 then nil end end])\n"[..],
        &b"h = {}\nputs(*[until c; h[:a] ||= 1 end])\n"[..],           // until body
        &b"h = {}\nputs(*[b.each { h[:a] ||= 1; break }])\n"[..],      // iterated block body
        &b"h = {}\nputs(*[b.each { |x| h[:a] ||= 1; next }])\n"[..],   // block next
        &b"h = {}\nputs(*[-> { h[:a] ||= 1 }.call])\n"[..],            // invoked lambda
        &b"h = {}\nputs(*[begin; nil; rescue; h[:a] ||= 1; retry; end])\n"[..],
        // A `next`-targeting arm inside a `for` body — `loop_iteration`
        // joins the sink scope even though the arm "exits" locally.
        &b"h = {}\nputs(*[for i in xs; x = foo rescue (h[:a] ||= 1; next) end])\n"[..],
        &b"h = {}\nputs(*[for i in xs; c && (h[:a] ||= 1; next) end])\n"[..],
        &b"h = {}\nputs(*[for i in xs; if c then h[:a] ||= 1; next end end])\n"[..],
        &b"h = {}\nputs(*[for i in xs; if c then h[:a] ||= 1; next else nil end end])\n"[..],
    ] {
        assert_eq!(index_writes(src), ["h"], "{src:?}");
    }
    // …but the scan prunes `defined?` operands (`NodeWalker`), and a `for`
    // body has NO writeback — only its fall-through join and `next` sink
    // land a write; `break`/`raise` arms drop.
    for src in [
        &b"h = {}\nputs(*[while c; defined?(h[:a] ||= 1) end])\n"[..],
        // A rescue arm that EXITS (no `retry` anywhere) is filtered from
        // the join (`live_rescue_results`) — its write drops with it.
        &b"h = {}\nputs(*[begin; nil; rescue; h[:a] ||= 1; raise \"e\"; end])\n"[..],
        &b"h = {}\nx = foo rescue (begin; nil; rescue; h[:a] ||= 1; raise \"e\"; end)\n"[..],
        // `for` joins only `next` arms and the fall-through; a `break`/
        // `raise` arm's content mutation is not a rebound local, so
        // `join_break_scopes` skips it.
        &b"h = {}\nputs(*[for i in xs; if c then h[:a] ||= 1; break end end])\n"[..],
        &b"h = {}\nputs(*[for i in xs; if c then h[:a] ||= 1; raise \"e\" end end])\n"[..],
        &b"h = {}\nputs(*[for i in xs; x = foo rescue (h[:a] ||= 1; break) end])\n"[..],
        &b"h = {}\nputs(*[for i in xs; c && (h[:a] ||= 1; break) end])\n"[..],
    ] {
        assert_eq!(index_writes(src), Vec::<String>::new(), "{src:?}");
    }
    // `for`'s fall-through join and `next` sink DO land the write — the
    // body scope joins the continuation, so even a write right before a
    // `break`/`raise` has already applied (f3/f7 probes).
    assert_eq!(
        index_writes(b"h = {}\nputs(*[for i in xs; h[:a] ||= 1 end])\n"),
        ["h"],
        "for body fall-through"
    );
    assert_eq!(
        index_writes(b"h = {}\nputs(*[for i in xs; h[:a] ||= 1; next end])\n"),
        ["h"],
        "for next sink"
    );
    assert_eq!(
        index_writes(b"h = {}\nputs(*[for i in xs; h[:a] ||= 1; break end])\n"),
        ["h"],
        "for break — write applied before the jump records"
    );
    assert_eq!(
        index_writes(b"h = {}\nputs(*[for i in xs; h[:a] ||= 1; raise \"e\" end])\n"),
        ["h"],
        "for raise — same"
    );
    // A lambda defined but never called is still text-seen by the scan —
    // the oracle widens there too (`l = -> { puts(*[h[:a] ||= 1]) }`):
    // recovery is position-static, so the write lowers whole.
    assert_eq!(
        index_writes(b"h = {}\nx = foo rescue -> { h[:a] ||= 1 }\n"),
        ["h"],
        "crossed lambda body"
    );
    assert_eq!(
        index_writes(b"h = {}\nputs(*[l = -> { h[:a] ||= 1 }])\n"),
        ["h"],
        "defined lambda body"
    );
}
/// `defined?`, `END`, `BEGIN`, `super` and `yield` are inert; any other
/// recovery (a `rescue` modifier) is `Recovered`. Every write stays in the
/// arena for the structural walks.
#[test]
fn statements_carriers_record_their_kind() {
    let kinds = |src: &[u8]| -> Vec<StatementsKind> {
        let ast = lower(&crate::parse(src));
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::Statements { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    };
    use StatementsKind::*;
    assert_eq!(kinds(b"defined?(w = 1)\n"), [Inert]);
    assert_eq!(kinds(b"END { w = 1 }\n"), [Inert]);
    assert_eq!(kinds(b"BEGIN { w = 1 }\n"), [Inert]);
    assert_eq!(kinds(b"super(w = 1)\n"), [Inert]);
    assert_eq!(kinds(b"def m\n  yield(w = 1)\nend\n"), [Inert]);
    assert_eq!(kinds(b"(w = 1) rescue nil\n"), [Recovered]);
    assert_eq!(kinds(b"\"#{w = 1}\"\n"), [Sequence]);
    let ast = lower(&crate::parse(b"x = 1\ndefined?(w = 1)\n"));
    let writes: Vec<(Span, bool)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::LocalVariableWrite { span, .. } => Some((*span, ast.in_inert_carrier(*span))),
            _ => None,
        })
        .collect();
    assert_eq!(writes.iter().map(|w| w.1).collect::<Vec<_>>(), [false, true]);
}

/// rigor-rs#137 (upstream rigor#1245): the recovery walk records a crossed
/// `BlockNode`/`LambdaNode`'s `locals` on each recovered child, so the shadow
/// pass can drop them from the enclosing scope even when no `Node::Call` /
/// `Node::Lambda` carries the closure.
#[test]
fn recovered_child_under_crossed_block_records_bound_names() {
    // `super { |o| o.f }` — the `super` wrapper is inert; the block inside is
    // CROSSED to reach the `o.f` call, which is lowered with `o` in its bound
    // set. A `super(…)` ARGUMENT recovered outside the block keeps `bound`
    // empty (it reads the enclosing scope).
    let inert_children = |ast: &LoweredAst| -> Vec<NodeId> {
        ast.iter()
            .flat_map(|(_, n)| match n {
                Node::Statements {
                    body,
                    kind: StatementsKind::Inert,
                    ..
                } => body.clone(),
                _ => Vec::new(),
            })
            .collect()
    };
    let ast = lower(&crate::parse(b"def m\n  super { |o| o.f }\n  super(o.g)\nend\n"));
    let children = inert_children(&ast);
    assert_eq!(children.len(), 2);
    assert_eq!(ast.closure_bound_names(children[0]), &["o".to_string()]);
    assert!(ast.closure_bound_names(children[1]).is_empty());
    // A lambda crossed the same way (`super ->(x) { x.f }`) records too.
    let ast = lower(&crate::parse(b"def m\n  super ->(x) { x.f }\nend\n"));
    let children = inert_children(&ast);
    assert_eq!(children.len(), 1);
    assert_eq!(ast.closure_bound_names(children[0]), &["x".to_string()]);
}

/// rigor-rs#493: the reference never enters a `super` block or a lambda in a
/// never-evaluated operand, and its scope walk reads every enclosing local
/// such a closure writes as `Dynamic[top]` (`closure_scope`). The recovery
/// walk records those names on each recovered child under the closure; a
/// call's own block in a `super` argument is entered and records none. A
/// crossed `def` body's locals join the bound set.
#[test]
fn recovered_child_under_unentered_closure_records_widened_names() {
    let inert_children = |ast: &LoweredAst| -> Vec<NodeId> {
        ast.iter()
            .flat_map(|(_, n)| match n {
                Node::Statements {
                    body,
                    kind: StatementsKind::Inert,
                    ..
                } => body.clone(),
                _ => Vec::new(),
            })
            .collect()
    };
    let c = vec!["c".to_string()];
    // The `super` block writes `c` (also through a nested block); its own
    // local `d` and parameter `x` are not enclosing writes.
    let ast = lower(&crate::parse(
        b"def m\n  c = [1]\n  super { |x| c.f; d = 1; [1].each { c = 2 } }\nend\n",
    ));
    let children = inert_children(&ast);
    assert_eq!(children.len(), 3);
    for &child in &children {
        assert_eq!(ast.closure_widened_names(child), c.as_slice());
    }
    // A lambda in a `super` argument is never entered either.
    let ast = lower(&crate::parse(b"def m\n  c = [1]\n  super(-> { c.f; c = 2 })\nend\n"));
    let children = inert_children(&ast);
    assert!(!children.is_empty());
    assert!(children.iter().all(|&id| ast.closure_widened_names(id) == c.as_slice()));
    // A call's block in a `super` argument is entered: nothing widens.
    let ast = lower(&crate::parse(b"def m\n  c = [1]\n  super(foo { c.f; c = 2 })\nend\n"));
    let children = inert_children(&ast);
    assert!(!children.is_empty());
    assert!(children.iter().all(|&id| ast.closure_widened_names(id).is_empty()));
    // A `def` crossed inside the block binds its own locals.
    let ast = lower(&crate::parse(b"def m\n  c = [1]\n  super { def q; c = 1; c.f; end }\nend\n"));
    let children = inert_children(&ast);
    assert!(!children.is_empty());
    assert!(children.iter().all(|&id| ast.closure_bound_names(id) == c.as_slice()));
}

#[test]
fn symbol_literals_keep_raw_source_and_unescaped() {
    // rigor-rs#292: `value` is Prism `unescaped` (decoded); `raw` is
    // `value_loc` source bytes (`symbol_type_for` / `node.value`).
    let ast = lower(&crate::parse(b":\"a\\nb\"\n:\"\\x41\"\n:foo\n"));
    let lits: Vec<(String, String)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::SymbolLit { value, raw, .. } => Some((value.clone(), raw.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        lits,
        [
            ("a\nb".to_string(), "a\\nb".to_string()),
            ("A".to_string(), "\\x41".to_string()),
            ("foo".to_string(), "foo".to_string()),
        ]
    );
}

#[test]
fn integer_literals_lower_across_i64_and_preserve_bignum_digits() {
    // Beyond `i32` used to lower to `0`; beyond `i64` `value` stays `None`
    // (never a wrong pin) while `digits` keeps the exact decimal spelling for
    // `Scalar::BigInt` (rigor-rs#194) — including a negative Bignum's sign.
    let src = b"[1, -2, 3_000_000_000, 0x7fff_ffff_ffff_ffff, \
                -9223372036854775808, 9223372036854775808, 100000000000000000000, \
                -9223372036854775809]\n";
    let ast = lower(&crate::parse(src));
    let lits: Vec<(Option<i64>, Option<String>)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::IntegerLit { value, digits, .. } => Some((*value, digits.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        lits,
        [
            (Some(1), None),
            (Some(-2), None),
            (Some(3_000_000_000), None),
            (Some(i64::MAX), None),
            (Some(i64::MIN), None),
            (None, Some("9223372036854775808".to_string())),
            (None, Some("100000000000000000000".to_string())),
            (None, Some("-9223372036854775809".to_string())),
        ]
    );
}

/// The exact decimal spellings below were computed with Python's arbitrary-
/// precision `int` — an independent oracle for the canonical string the
/// lowering must produce (rigor-rs#860).
#[test]
fn bignum_decimal_spelling_is_exact_across_bases_underscores_and_signs() {
    let binary_120 = "1011".repeat(30);
    let src = format!(
        "[0d123456789012345678901234567890, 0xFFFFFFFFFFFFFFFFFFFFF, \
         0o777777777777777777777777, 0b{binary_120}, \
         1_000_000_000_000_000_000_000, 0xdead_beef_cafe_f00d_1234_5678_9abc, \
         07777777777777777777777777, -0xFFFFFFFFFFFFFFFFFFFF, \
         0x000FFFFFFFFFFFFFFFFFFFFF, 9_9_9_9_9]\n"
    );
    let ast = lower(&crate::parse(src.as_bytes()));
    let lits: Vec<(Option<i64>, Option<String>)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::IntegerLit { value, digits, .. } => Some((*value, digits.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        lits,
        [
            // `0d` explicit decimal.
            (None, Some("123456789012345678901234567890".to_string())),
            // Hex, 21 F digits.
            (None, Some("19342813113834066795298815".to_string())),
            // `0o` explicit octal, 24 sevens.
            (None, Some("4722366482869645213695".to_string())),
            // Binary, 120 bits of `1011`.
            (None, Some("974767196908938306796125177538919355".to_string())),
            // Underscored decimal, 10^21.
            (None, Some("1000000000000000000000".to_string())),
            // Underscored hex.
            (None, Some("4516460496169396308015553709644476".to_string())),
            // LEGACY octal (leading `0`), 25 sevens.
            (None, Some("37778931862957161709567".to_string())),
            // A negative hex Bignum keeps its sign in the spelling.
            (None, Some("-1208925819614629174706175".to_string())),
            // Leading zeros where legal (hex) contribute nothing.
            (None, Some("19342813113834066795298815".to_string())),
            // Underscored small value still fits `i64` — no Bignum digits.
            (Some(99999), None),
        ]
    );
}

/// The pre-#860 conversion algorithm — repeated division of the whole limb
/// vector by 10^9 — kept verbatim in the tests as an oracle over the SAME
/// limbs prism produces, so the num-bigint conversion is validated against
/// the implementation it replaced on arbitrarily generated inputs.
#[cfg(test)]
fn naive_limb_decimal(negative: bool, digits: &[u32]) -> String {
    const CHUNK: u64 = 1_000_000_000;
    let mut digits = digits.to_vec();
    let mut chunks: Vec<u64> = Vec::new();
    while !digits.is_empty() {
        let mut rem: u64 = 0;
        for d in digits.iter_mut().rev() {
            let cur = (rem << 32) | u64::from(*d);
            *d = (cur / CHUNK) as u32;
            rem = cur % CHUNK;
        }
        while digits.last() == Some(&0) {
            digits.pop();
        }
        chunks.push(rem);
    }
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    match chunks.last() {
        None => out.push('0'),
        Some(&top) => {
            out.push_str(&top.to_string());
            for &chunk in chunks.iter().rev().skip(1) {
                out.push_str(&format!("{chunk:09}"));
            }
        }
    }
    out
}

#[test]
fn bignum_decimal_spelling_matches_chunk_division_oracle_on_generated_literals() {
    use ruby_prism::Visit as _;

    struct LimbInts(Vec<(bool, Vec<u32>)>);
    impl<'pr> ruby_prism::Visit<'pr> for LimbInts {
        fn visit_integer_node(&mut self, node: &ruby_prism::IntegerNode<'pr>) {
            let value = node.value();
            let (negative, digits) = value.to_u32_digits();
            self.0.push((negative, digits.to_vec()));
        }
    }

    // Deterministic xorshift64 stream — no rand dependency.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    // ~500-digit decimal (leading digit non-zero so it is not octal),
    // ~640-digit hex with underscores, ~2048-bit binary. Each well past the
    // Bignum threshold and exercising different limb alignments.
    let mut decimal = String::from(char::from(b'1' + (next() % 9) as u8));
    for _ in 0..499 {
        decimal.push(char::from(b'0' + (next() % 10) as u8));
    }
    let mut hex = String::from("0x");
    hex.push(char::from(b'1' + (next() % 9) as u8)); // digit-only leading nibble 1..=9 (valid hex, nonzero)
    for i in 1..640u32 {
        let nibble = (next() % 16) as u8;
        hex.push(char::from(if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 }));
        if i % 4 == 3 && i + 1 < 640 {
            hex.push('_');
        }
    }
    let mut binary = String::from("0b1");
    for _ in 0..2047 {
        binary.push(char::from(b'0' + (next() % 2) as u8));
    }

    for lit in [decimal, hex, binary] {
        let src = format!("x = {lit}\n");
        let result = crate::parse(src.as_bytes());
        let mut ints = LimbInts(Vec::new());
        ints.visit(&result.node());
        assert_eq!(ints.0.len(), 1, "expected exactly one integer literal");
        let (negative, limbs) = &ints.0[0];
        let expected = naive_limb_decimal(*negative, limbs);

        let ast = lower(&result);
        let digits = ast
            .iter()
            .find_map(|(_, n)| match n {
                Node::IntegerLit { digits, .. } => digits.clone(),
                _ => None,
            })
            .expect("expected an IntegerLit");
        assert_eq!(
            digits, expected,
            "decimal spelling diverged from the chunk-division oracle"
        );
    }
}

#[test]
fn local_write_records_name_span() {
    // The name_span anchors on the NAME token only (`result`), not the whole
    // `result = 1` — mirroring the reference's `from_name_loc`.
    let src = b"result = 1\n";
    let ast = lower(&crate::parse(src));
    let name_span = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::LocalVariableWrite { name, name_span, .. } if name == "result" => {
                Some(*name_span)
            }
            _ => None,
        })
        .expect("expected a LocalVariableWrite for `result`");
    assert_eq!(&src[name_span.0..name_span.1], b"result");
}

#[test]
fn lowers_interpolated_string_to_node() {
    // `"a#{x}b"` lowers to an InterpolatedString whose parts are non-empty
    // (the `#{x}` segment is lowered, keeping its calls reachable).
    let src = b"\"a#{x}b\"\n";
    let result = crate::parse(src);
    let ast = lower(&result);

    let parts = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::InterpolatedString { parts, .. } => Some(parts.clone()),
            _ => None,
        })
        .expect("expected an InterpolatedString node");
    assert!(!parts.is_empty(), "expected non-empty interpolation parts");
}

#[test]
fn lowers_call_positional_arguments() {
    // `s.include?("e", "x")` lowers two positional string-literal args, in
    // source order, as children of the Call node.
    let src = b"s = \"Hello\"\ns.include?(\"e\", \"x\")\n";
    let result = crate::parse(src);
    let ast = lower(&result);

    let args = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::Call { method, args, .. } if method == "include?" => Some(args.clone()),
            _ => None,
        })
        .expect("expected an include? Call node");
    assert_eq!(args.len(), 2, "expected two positional args");
    let vals: Vec<String> = args
        .iter()
        .map(|id| match ast.get(*id) {
            Node::StringLit { value, .. } => value.clone(),
            other => panic!("expected StringLit arg, got {other:?}"),
        })
        .collect();
    assert_eq!(vals, vec!["e".to_string(), "x".to_string()]);
}

#[test]
fn lowers_nil_true_false_symbol_float_literals() {
    let src = b"nil\ntrue\nfalse\n:foo\n3.5\n";
    let result = crate::parse(src);
    let ast = lower(&result);
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::NilLit { .. })));
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::TrueLit { .. })));
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::FalseLit { .. })));
    assert!(ast.iter().any(|(_, n)| {
        matches!(n, Node::SymbolLit { value, raw, .. } if value == "foo" && raw == "foo")
    }));
    assert!(ast
        .iter()
        .any(|(_, n)| matches!(n, Node::FloatLit { value, .. } if (*value - 3.5).abs() < f64::EPSILON)));
}

#[test]
fn lowering_is_total_for_unhandled_nodes() {
    // A construct still outside the owned subset (a `yield`) must lower
    // without panicking, landing in `Other`.
    let src = b"def foo; yield; end\n";
    let result = crate::parse(src);
    let ast = lower(&result);
    assert!(!ast.is_empty());
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::Other { .. })));
}

/// True iff the arena contains a `Call` to `method`.
fn has_call(ast: &LoweredAst, method: &str) -> bool {
    ast.iter()
        .any(|(_, n)| matches!(n, Node::Call { method: m, .. } if m == method))
}

#[test]
fn lowers_call_inside_method_def() {
    // A call in a `def` body must reach the arena (the whole point).
    let src = b"def slug(t)\n  t.downcase\nend\n";
    let ast = lower(&crate::parse(src));
    assert!(
        ast.iter().any(|(_, n)| matches!(n, Node::Definition { .. })),
        "expected a Definition node for the def"
    );
    assert!(has_call(&ast, "downcase"), "call inside def must be lowered");
}

#[test]
fn lowers_parameter_default_value_calls() {
    // C2: a call inside a POSITIONAL or KEYWORD parameter default must reach
    // the arena so the call rules can witness a typo on a literal/constant
    // receiver there (the reference checks parameter defaults).
    let src = b"def f(t = Time.current, a: Foo.bar)\n  t\nend\n";
    let ast = lower(&crate::parse(src));
    assert!(has_call(&ast, "current"), "positional default call must be lowered");
    assert!(has_call(&ast, "bar"), "keyword default call must be lowered");
}

#[test]
fn lowers_calls_inside_if_and_else_branches() {
    let src = b"if x\n  a.foo\nelse\n  b.bar\nend\n";
    let ast = lower(&crate::parse(src));
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::If { .. })));
    assert!(has_call(&ast, "foo"), "then-branch call must be lowered");
    assert!(has_call(&ast, "bar"), "else-branch call must be lowered");
}

#[test]
fn lowers_if_and_unless_keyword_distinctly() {
    // The `is_unless` flag must survive lowering: Prism keeps `IfNode` and
    // `UnlessNode` distinct, and `flow.unreachable-branch` relies on the
    // keyword to decide which branch a literal predicate kills. Both keywords
    // must also preserve BOTH branches (then + else).
    let if_ast = lower(&crate::parse(b"if x\n  a.foo\nelse\n  b.bar\nend\n"));
    let (_, if_node) = if_ast
        .iter()
        .find(|(_, n)| matches!(n, Node::If { .. }))
        .expect("if must lower to a Node::If");
    match if_node {
        Node::If { is_unless, then_body, else_body, .. } => {
            assert!(!is_unless, "`if` must lower with is_unless == false");
            assert!(!then_body.is_empty(), "then branch preserved");
            assert!(!else_body.is_empty(), "else branch preserved");
        }
        _ => unreachable!(),
    }

    let unless_ast = lower(&crate::parse(b"unless x\n  a.foo\nelse\n  b.bar\nend\n"));
    let (_, unless_node) = unless_ast
        .iter()
        .find(|(_, n)| matches!(n, Node::If { .. }))
        .expect("unless must lower to a Node::If");
    match unless_node {
        Node::If { is_unless, then_body, else_body, .. } => {
            assert!(is_unless, "`unless` must lower with is_unless == true");
            assert!(!then_body.is_empty(), "then (unless body) preserved");
            assert!(!else_body.is_empty(), "else branch preserved");
        }
        _ => unreachable!(),
    }
}

#[test]
fn lowers_calls_inside_case_when_branches() {
    let src = b"case v\nwhen 1\n  a.foo\nwhen 2\n  b.bar\nelse\n  c.baz\nend\n";
    let ast = lower(&crate::parse(src));
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::Case { .. })));
    assert!(has_call(&ast, "foo"));
    assert!(has_call(&ast, "bar"));
    assert!(has_call(&ast, "baz"));
}

/// A `when` clause lowers to the dedicated `When` variant with its
/// conditions and body in SEPARATE lists (multi-condition clauses keep
/// every condition), and the `Case`'s branches are those `When` nodes.
#[test]
fn lowers_when_clause_with_split_conditions_and_body() {
    let src = b"case v\nwhen 1, 2\n  a.foo\nwhen 3\nelse\n  c.baz\nend\n";
    let ast = lower(&crate::parse(src));
    let branches = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::Case { branches, .. } => Some(branches.clone()),
            _ => None,
        })
        .expect("case present");
    assert_eq!(branches.len(), 2);
    match ast.get(branches[0]) {
        Node::When { conditions, body, .. } => {
            assert_eq!(conditions.len(), 2, "both conditions kept");
            assert_eq!(body.len(), 1, "body separate from conditions");
        }
        other => panic!("first branch must be a When, got {other:?}"),
    }
    // An empty-bodied `when` keeps its condition and an empty body.
    match ast.get(branches[1]) {
        Node::When { conditions, body, .. } => {
            assert_eq!(conditions.len(), 1);
            assert!(body.is_empty());
        }
        other => panic!("second branch must be a When, got {other:?}"),
    }
    // A `case`/`in` pattern branch still uses the BeginRescue carrier.
    let pm = lower(&crate::parse(b"case v\nin [x]\n  a.foo\nend\n"));
    let pm_branches = pm
        .iter()
        .find_map(|(_, n)| match n {
            Node::Case { branches, .. } => Some(branches.clone()),
            _ => None,
        })
        .expect("case/in present");
    assert!(matches!(pm.get(pm_branches[0]), Node::BeginRescue { .. }));
}

#[test]
fn lowers_calls_inside_loops_and_begin_rescue() {
    let w = lower(&crate::parse(b"while x\n  a.foo\nend\n"));
    assert!(w.iter().any(|(_, n)| matches!(n, Node::Loop { .. })));
    assert!(has_call(&w, "foo"));

    let b = lower(&crate::parse(b"begin\n  a.foo\nrescue => e\n  b.bar\nensure\n  c.baz\nend\n"));
    assert!(b.iter().any(|(_, n)| matches!(n, Node::BeginRescue { .. })));
    assert!(has_call(&b, "foo"));
    assert!(has_call(&b, "bar"));
    assert!(has_call(&b, "baz"));
}

#[test]
fn defined_operand_drops_calls_but_keeps_local_reads() {
    // Upstream #318 (pin v0.3.4): `defined?`'s operand is never evaluated, so
    // no call under it is reachable code — but the reference's
    // `DeadAssignmentCollector` still counts the local reads there, so those
    // must survive.
    let ast = lower(&crate::parse(b"defined?(s.frobnicate)\n"));
    assert!(!has_call(&ast, "frobnicate"), "a call under defined? is not live code");

    let ast = lower(&crate::parse(b"defined?(helper_method)\n"));
    assert!(
        !has_call(&ast, "helper_method"),
        "an implicit-self call under defined? is not live code either"
    );

    let ast = lower(&crate::parse(b"y = 1\ndefined?(y)\n"));
    assert!(
        ast.iter()
            .any(|(_, n)| matches!(n, Node::LocalVariableRead { name, .. } if name == "y")),
        "a local read under defined? is still a read"
    );

    // Through a suppressed call: `defined?(foo(z))` still reads `z`.
    let ast = lower(&crate::parse(b"z = 1\ndefined?(foo(z))\n"));
    assert!(!has_call(&ast, "foo"), "the call itself stays out");
    assert!(
        ast.iter()
            .any(|(_, n)| matches!(n, Node::LocalVariableRead { name, .. } if name == "z")),
        "a read inside a suppressed call is still a read"
    );

    // The parenthesised guard leaves the second call OUTSIDE the operand.
    let ast = lower(&crate::parse(b"defined?(x) && \"lit\".frobparened\n"));
    assert!(
        has_call(&ast, "frobparened"),
        "a call outside the operand is live code"
    );

    // A `defined?` buried in an unhandled wrapper is recovered whole, so the
    // suppression still applies to its operand.
    let ast = lower(&crate::parse(b"def m\n  super(defined?(q.frobwrapped))\nend\n"));
    assert!(
        !has_call(&ast, "frobwrapped"),
        "a wrapped defined? operand is suppressed too"
    );
}

/// rigor-rs#1272: block presence is its own lowering fact. An EMPTY literal
/// block (`{ }`, `{ |x| }`, comment-only `do…end`) and the bare anonymous
/// block pass `&` all lower to an empty `block_body`, but Prism's
/// `CallNode#block` is present for every one of them, so `has_block` is true.
#[test]
fn has_block_flag_marks_empty_and_anonymous_blocks() {
    for (src, want) in [
        (&b"m\n"[..], false),
        (b"m()\n", false),
        (b"m { }\n", true),
        (b"m { |x| }\n", true),
        (b"m do # comment\nend\n", true),
        (b"def g(&) = m(&)\n", true),
        (b"m(&b)\n", true),
    ] {
        let ast = lower(&crate::parse(src));
        let (has_block, body_empty) = ast
            .iter()
            .find_map(|(_, n)| match n {
                Node::Call { method, has_block, block_body, .. } if method == "m" => {
                    Some((*has_block, block_body.is_empty()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no `m` call in {:?}", String::from_utf8_lossy(src)));
        assert_eq!(has_block, want, "{:?}", String::from_utf8_lossy(src));
        // The empty-block spellings that motivated #1272 still have no body
        // statements; only `has_block` records that a block is attached.
        if want && !src.windows(2).any(|w| w == b"&b") {
            assert!(
                body_empty,
                "expected empty block_body for {:?}",
                String::from_utf8_lossy(src)
            );
        }
    }
}

#[test]
fn lowers_call_inside_block_body() {
    // `[1,2].each { |n| n.foo }` — the block's inner call must be lowered.
    let src = b"[1, 2].each { |n| n.foo }\n";
    let ast = lower(&crate::parse(src));
    assert!(has_call(&ast, "foo"), "block-body call must be lowered");
    // The outer `each` call carries the block body ids.
    let has_block = ast.iter().any(|(_, n)| {
        matches!(n, Node::Call { method, block_body, .. } if method == "each" && !block_body.is_empty())
    });
    assert!(has_block, "the each call should record its block body");
}

#[test]
fn safe_nav_flag_distinguishes_dot_from_amp_dot() {
    // `x&.foo` lowers with safe_nav: true; `x.foo` with safe_nav: false.
    let safe = lower(&crate::parse(b"x&.foo\n"));
    let safe_flag = safe.iter().find_map(|(_, n)| match n {
        Node::Call { method, safe_nav, .. } if method == "foo" => Some(*safe_nav),
        _ => None,
    });
    assert_eq!(safe_flag, Some(true), "x&.foo must lower safe_nav: true");

    let plain = lower(&crate::parse(b"x.foo\n"));
    let plain_flag = plain.iter().find_map(|(_, n)| match n {
        Node::Call { method, safe_nav, .. } if method == "foo" => Some(*safe_nav),
        _ => None,
    });
    assert_eq!(plain_flag, Some(false), "x.foo must lower safe_nav: false");
}

#[test]
fn lowers_array_and_hash_literals() {
    let a = lower(&crate::parse(b"[1, 2, 3]\n"));
    assert!(a.iter().any(|(_, n)| matches!(n, Node::ArrayLit { .. })));
    let h = lower(&crate::parse(b"{ a: 1, b: 2 }\n"));
    assert!(h.iter().any(|(_, n)| matches!(n, Node::HashLit { .. })));
}

#[test]
fn lowers_call_inside_keyword_hash_value() {
    // Bare keyword args wrap a KeywordHashNode; the value call must be lowered.
    let src = b"foo(wait: 30.minutes)\n";
    let ast = lower(&crate::parse(src));
    assert!(
        has_call(&ast, "minutes"),
        "keyword-hash value call must be lowered"
    );
}

#[test]
fn lowers_calls_inside_parenthesized_range_bounds() {
    // `(30.seconds)..(10.minutes)` — both parenthesized bounds must be reachable.
    let src = b"x = (30.seconds)..(10.minutes)\n";
    let ast = lower(&crate::parse(src));
    assert!(has_call(&ast, "seconds"), "parenthesized left-bound call must be lowered");
    assert!(has_call(&ast, "minutes"), "parenthesized right-bound call must be lowered");
}

#[test]
fn lowers_logical_operands() {
    // Both sides of `&&` must be reachable.
    let src = b"a.foo && b.bar\n";
    let ast = lower(&crate::parse(src));
    assert!(ast.iter().any(|(_, n)| matches!(n, Node::Logical { .. })));
    assert!(has_call(&ast, "foo"));
    assert!(has_call(&ast, "bar"));
}

#[test]
fn variable_reads_and_writes_carry_their_sigilled_name() {
    // The #521 untyped-argument gate keys an ivar/cvar/gvar root on this
    // spelling, and it is the ONLY discriminator between the three kinds
    // (they share one nameless-until-now node variant). Prism's `name` is
    // already sigilled (`:@x`, `:@@x`, `:$x`); pin that it stays that way.
    let ast = lower(&crate::parse(b"@@c = 1\n$g = 2\n@i.foo\n@@c.bar\n$g.baz\n"));
    let names: Vec<&str> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::VariableRead { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["@i", "@@c", "$g"]);
    let writes: Vec<&str> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::VariableWrite { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(writes, vec!["@@c", "$g"]);
}

#[test]
fn lowers_ivar_and_constant_writes_recursively() {
    // The assigned value's call must be lowered.
    let iv = lower(&crate::parse(b"@x = a.foo\n"));
    assert!(iv.iter().any(
        |(_, n)| matches!(n, Node::InstanceVariableWrite { name, .. } if name == "@x")
    ));
    assert!(has_call(&iv, "foo"));
    let cw = lower(&crate::parse(b"FOO = a.bar\n"));
    assert!(cw.iter().any(|(_, n)| matches!(n, Node::ConstantWrite { .. })));
    assert!(has_call(&cw, "bar"));
}

#[test]
fn lowers_call_inside_string_interpolation() {
    let src = b"x = \"hi #{a.foo}\"\n";
    let ast = lower(&crate::parse(src));
    assert!(has_call(&ast, "foo"), "interpolated call must be lowered");
}

/// Locate the single `ClassDef` and return its (name, superclass, methods).
fn class_def(ast: &LoweredAst) -> (String, Option<String>, Vec<String>) {
    ast.iter()
        .find_map(|(_, n)| match n {
            Node::ClassDef { name, superclass, methods, .. } => {
                Some((name.clone(), superclass.clone(), methods.clone()))
            }
            _ => None,
        })
        .expect("expected a ClassDef node")
}

#[test]
fn lowers_class_def_name_super_and_methods() {
    // `class Point; def x; end; def y; end; end` — name "Point", no super,
    // instance methods [x, y]. The body's calls still reach the arena.
    let src = b"class Point\n  def x\n    1\n  end\n  def y\n    @a.foo\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let (name, sup, methods) = class_def(&ast);
    assert_eq!(name, "Point");
    assert_eq!(sup, None);
    assert_eq!(methods, vec!["x".to_string(), "y".to_string()]);
    // A call inside a method body is still lowered (reachability preserved).
    assert!(has_call(&ast, "foo"), "call inside def body must be lowered");
}

#[test]
fn lowers_class_def_superclass_name() {
    // `class User < ApplicationRecord; end` — superclass recorded as the
    // simple last-component name.
    let ast = lower(&crate::parse(b"class User < ApplicationRecord\nend\n"));
    let (name, sup, _) = class_def(&ast);
    assert_eq!(name, "User");
    assert_eq!(sup.as_deref(), Some("ApplicationRecord"));
}

#[test]
fn lowers_namespaced_class_name_and_super_path() {
    // `class Foo::Bar < Base::Thing; end` — dotted name, super last comp.
    let ast = lower(&crate::parse(b"class Foo::Bar < Base::Thing\nend\n"));
    let (name, sup, _) = class_def(&ast);
    assert_eq!(name, "Foo::Bar");
    assert_eq!(sup.as_deref(), Some("Thing"));
}

#[test]
fn singleton_def_is_not_an_instance_method() {
    // `def self.make` is a singleton method — it must NOT be collected as an
    // instance method (else `X.new.make` would wrongly look defined).
    let ast = lower(&crate::parse(b"class C\n  def self.make\n  end\n  def go\n  end\nend\n"));
    let (_, _, methods) = class_def(&ast);
    assert_eq!(methods, vec!["go".to_string()]);
}

#[test]
fn reopened_class_lowers_two_class_defs() {
    // Two `class C` bodies lower to two ClassDef nodes; the SourceIndex
    // unions them (tested in rigor-infer). Here we just assert both appear.
    let ast = lower(&crate::parse(b"class C\n  def a\n  end\nend\nclass C\n  def b\n  end\nend\n"));
    let defs: Vec<_> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::ClassDef { name, methods, .. } => Some((name.clone(), methods.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(defs.len(), 2);
    assert_eq!(defs[0], ("C".to_string(), vec!["a".to_string()]));
    assert_eq!(defs[1], ("C".to_string(), vec!["b".to_string()]));
}

/// The `method_bodies` of the single ClassDef in `ast`.
fn class_method_bodies(ast: &LoweredAst) -> Vec<MethodBody> {
    ast.iter()
        .find_map(|(_, n)| match n {
            Node::ClassDef { method_bodies, .. } => Some(method_bodies.clone()),
            _ => None,
        })
        .expect("expected a ClassDef node")
}

#[test]
fn harvests_method_body_with_name() {
    // `def full_name; "#{first} #{last}"; end` — harvested as ("full_name",
    // <non-empty body>, has_explicit_return=false).
    let src = b"class User\n  def full_name\n    \"#{first} #{last}\"\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let mbs = class_method_bodies(&ast);
    assert_eq!(mbs.len(), 1);
    assert_eq!(mbs[0].name, "full_name");
    assert!(!mbs[0].body.is_empty(), "body ids must be captured");
    assert!(!mbs[0].has_explicit_return);
}

#[test]
fn harvest_excludes_singleton_def() {
    // `def self.make` is a singleton method — not harvested as a tier-4b body.
    let src = b"class C\n  def self.make\n    1\n  end\n  def go\n    2\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let mbs = class_method_bodies(&ast);
    let names: Vec<_> = mbs.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, vec!["go".to_string()]);
}

#[test]
fn harvest_excludes_nested_and_conditional_defs() {
    // A def inside an `if` and a def inside an inner class are NOT direct
    // children of the outer class body, so they are not harvested for it.
    let src = b"class Outer\n  def direct\n    1\n  end\n  if cond\n    def conditional\n      2\n    end\n  end\n  class Inner\n    def nested\n      3\n    end\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    // Locate the OUTER ClassDef (name "Outer") specifically.
    let mbs = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::ClassDef { name, method_bodies, .. } if name == "Outer" => {
                Some(method_bodies.clone())
            }
            _ => None,
        })
        .expect("expected an Outer ClassDef");
    let names: Vec<_> = mbs.iter().map(|m| m.name.clone()).collect();
    assert_eq!(names, vec!["direct".to_string()]);
}

#[test]
fn harvest_records_has_explicit_return() {
    // A body with `return` is flagged; a tail-only body is not.
    let with = lower(&crate::parse(
        b"class C\n  def m\n    return 1 if x\n    2\n  end\nend\n",
    ));
    assert!(class_method_bodies(&with)[0].has_explicit_return);
    let without = lower(&crate::parse(b"class C\n  def m\n    1\n  end\nend\n"));
    assert!(!class_method_bodies(&without)[0].has_explicit_return);
}

#[test]
fn lowers_module_def_name_and_methods() {
    let ast = lower(&crate::parse(b"module M\n  def helper\n  end\nend\n"));
    let (name, methods) = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::ModuleDef { name, methods, .. } => Some((name.clone(), methods.clone())),
            _ => None,
        })
        .expect("expected a ModuleDef node");
    assert_eq!(name, "M");
    assert_eq!(methods, vec!["helper".to_string()]);
}

// --- ADR-35 slice 1: visibility-table + include discovery ----------------

/// The `(method_visibilities, includes)` of the single ClassDef in `ast`.
fn class_vis_includes(
    ast: &LoweredAst,
) -> (Vec<(String, Visibility)>, Vec<String>) {
    ast.iter()
        .find_map(|(_, n)| match n {
            Node::ClassDef { method_visibilities, includes, .. } => {
                Some((method_visibilities.clone(), includes.clone()))
            }
            _ => None,
        })
        .expect("expected a ClassDef node")
}

#[test]
fn discovers_bare_modifier_flips_running_default() {
    // `def a` is public; after a bare `private`, `def b` is private; a
    // subsequent bare `public` makes `def c` public again.
    let src = b"class C\n  def a\n  end\n  private\n  def b\n  end\n  public\n  def c\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, _) = class_vis_includes(&ast);
    assert_eq!(
        vis,
        vec![
            ("a".to_string(), Visibility::Public),
            ("b".to_string(), Visibility::Private),
            ("c".to_string(), Visibility::Public),
        ]
    );
}

#[test]
fn discovers_named_arg_back_patch() {
    // `private :foo` back-patches an already-recorded `foo` to private,
    // leaving the running default (and `bar`) public.
    let src = b"class C\n  def foo\n  end\n  def bar\n  end\n  private :foo\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, _) = class_vis_includes(&ast);
    assert_eq!(
        vis,
        vec![
            ("foo".to_string(), Visibility::Private),
            ("bar".to_string(), Visibility::Public),
        ]
    );
}

#[test]
fn discovers_string_arg_back_patch() {
    // `protected "foo"` (a string literal arg) marks `foo` protected.
    let src = b"class C\n  def foo\n  end\n  protected \"foo\"\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, _) = class_vis_includes(&ast);
    assert_eq!(vis, vec![("foo".to_string(), Visibility::Protected)]);
}

#[test]
fn private_def_modifier_records_at_the_calls_visibility() {
    // v0.4.4 (#1819/#1911): `private def foo` records `foo` at the CALL's
    // visibility, whatever the running default (`private; public def bar` is
    // public), and leaves the default alone (`baz` stays private).
    let src = b"class C\n  private def foo\n  end\n  private\n  public def bar = 1\n  def baz = 1\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, _) = class_vis_includes(&ast);
    assert_eq!(
        vis,
        vec![
            ("foo".to_string(), Visibility::Private),
            ("bar".to_string(), Visibility::Public),
            ("baz".to_string(), Visibility::Private),
        ]
    );
}

#[test]
fn self_send_array_and_attr_visibility_forms() {
    // v0.4.4 (#1633): `self.private` and `send(:protected)` toggle; `private
    // %i[..]` back-patches each literal; an `attr_*` member re-marks a
    // recorded name (never creates one); the table is last-write-wins.
    let src = b"class C\n  def a = 1\n  def b = 1\n  def x = 1\n  self.private\n  def c = 1\n  \
send(:protected)\n  def d = 1\n  public %i[a c]\n  attr_reader :x, :y\n  def b = 2\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, _) = class_vis_includes(&ast);
    assert_eq!(
        vis,
        vec![
            ("a".to_string(), Visibility::Public),
            ("b".to_string(), Visibility::Protected),
            ("x".to_string(), Visibility::Protected),
            ("c".to_string(), Visibility::Public),
            ("d".to_string(), Visibility::Protected),
        ]
    );
}

#[test]
fn discovers_include_and_prepend_full_path() {
    // `include Foo::Bar` / `prepend Baz` collect the FULL written constant
    // path (so the override walk can resolve against lexical nesting).
    let src = b"class C\n  include Foo::Bar\n  prepend Baz\n  def a\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let (_, includes) = class_vis_includes(&ast);
    assert_eq!(includes, vec!["Foo::Bar".to_string(), "Baz".to_string()]);
}

#[test]
fn singleton_def_excluded_from_visibility_table() {
    // `def self.x` is a singleton method — never in the visibility table.
    let src = b"class C\n  private\n  def self.x\n  end\n  def y\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, _) = class_vis_includes(&ast);
    // Only the instance method `y` (at the running private default) appears.
    assert_eq!(vis, vec![("y".to_string(), Visibility::Private)]);
}

#[test]
fn module_discovers_visibility_and_includes() {
    // The ModuleDef carries the same tables.
    let src = b"module M\n  include Helper\n  def a\n  end\n  private\n  def b\n  end\nend\n";
    let ast = lower(&crate::parse(src));
    let (vis, includes) = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::ModuleDef { method_visibilities, includes, .. } => {
                Some((method_visibilities.clone(), includes.clone()))
            }
            _ => None,
        })
        .expect("expected a ModuleDef node");
    assert_eq!(
        vis,
        vec![
            ("a".to_string(), Visibility::Public),
            ("b".to_string(), Visibility::Private),
        ]
    );
    assert_eq!(includes, vec!["Helper".to_string()]);
}

#[test]
fn definition_records_name_span_on_name_token() {
    // The `Definition` node anchors `name_span` on the method-NAME token.
    let src = b"def foo\nend\n";
    let ast = lower(&crate::parse(src));
    let name_span = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::Definition { name: Some(nm), name_span: Some(sp), .. } if nm == "foo" => {
                Some(*sp)
            }
            _ => None,
        })
        .expect("expected a named Definition");
    assert_eq!(&src[name_span.0..name_span.1], b"foo");
}

#[test]
fn lowers_valued_break_and_next_as_jump_carriers() {
    // rigor-rs#140: `break e` / `next e` keep their value expressions in a
    // `StatementsKind::Jump` carrier — the exactly-once block-timing proof
    // discriminates the kind, and the values stay lowered/reachable.
    let src = b"[1].each { break \"s\" }
[1].each { next 1 }
";
    let ast = lower(&crate::parse(src));

    let mut kinds = Vec::new();
    for (_, n) in ast.iter() {
        if let Node::Statements { body, kind: StatementsKind::Jump(jk), .. } = n {
            assert_eq!(body.len(), 1, "valued jump carries exactly one arg");
            kinds.push(*jk);
        }
    }
    assert_eq!(kinds, vec![JumpKind::Break, JumpKind::Next]);
}

#[test]
fn lowers_bare_break_and_next_as_tagged_other() {
    // The argument-less forms stay the tagged `Node::Other` leaf.
    let src = b"[1].each { break }
[1].each { next }
";
    let ast = lower(&crate::parse(src));

    let mut kinds = Vec::new();
    for (_, n) in ast.iter() {
        if let Node::Other { jump: Some(jk), .. } = n {
            kinds.push(*jk);
        }
    }
    assert_eq!(kinds, vec![JumpKind::Break, JumpKind::Next]);
}

#[test]
fn lowers_redo_and_retry_as_jump_carriers() {
    // `redo` / `retry` take no argument list; they lower to `Jump` carriers
    // with an empty `body` so `never_completes_normally?` can see them.
    let src = b"[1].each { redo }\nbegin\nrescue\n  retry\nend\n";
    let ast = lower(&crate::parse(src));

    let mut kinds = Vec::new();
    for (_, n) in ast.iter() {
        if let Node::Statements { body, kind: StatementsKind::Jump(jk), .. } = n {
            assert!(body.is_empty(), "argument-less jump carries no children");
            kinds.push(*jk);
        }
    }
    assert_eq!(kinds, vec![JumpKind::Redo, JumpKind::Retry]);
}

#[test]
fn call_records_explicit_arg_list_presence() {
    // `x.tap` and `x.tap()` both lower `args: []` AND both leave
    // `explicit_arg_list` false — Prism produces no ArgumentsNode for
    // empty parens, and the reference's `node.arguments` gate (rigor#1105)
    // sees the same nil. Only a non-empty argument list sets the flag.
    let src = b"x.tap { }\nx.tap() { }\nx.tap(1) { }\nx.tap\n";
    let ast = lower(&crate::parse(src));

    let flags: Vec<bool> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::Call { method, explicit_arg_list, .. } if method == "tap" => {
                Some(*explicit_arg_list)
            }
            _ => None,
        })
        .collect();
    assert_eq!(flags, vec![false, false, true, false]);
}

#[test]
fn begin_rescue_main_body_excludes_rescue_else_ensure() {
    // `main_body` is JUST the protected statements — the flat `body` still
    // appends the rescue / `else` / `ensure` children, but an `else` must
    // not count toward `never_completes_normally?` (rigor-rs#140).
    let src = b"begin\n  \"x\"\nrescue\n  \"r\"\nelse\n  \"e\"\nensure\n  \"n\"\nend\n";
    let ast = lower(&crate::parse(src));

    let (body, main_body, ensure_body) = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::BeginRescue { body, main_body, ensure_body, .. } => {
                Some((body.clone(), main_body.clone(), ensure_body.clone()))
            }
            _ => None,
        })
        .expect("expected a BeginRescue node");
    assert_eq!(main_body.len(), 1, "main_body holds only the protected stmt");
    assert_eq!(ensure_body.len(), 1, "ensure_body holds only the ensure stmt");
    assert_eq!(body.len(), 4, "flat body still appends every clause");
    assert_eq!(&body[..main_body.len()], &main_body[..]);
}

/// rigor-rs#418: one source for each of the 19 Prism types no fixture holds
/// (14 carrier writes, then 5 owned variants), plus `a[i] += 1`: 20 sources.
/// So the debug `check_families_disjoint` runs on every one of the 19.
/// Before this, a second family claiming `$g &&= v` passed every test
/// (Mutant C).
#[test]
fn lowers_the_prism_types_no_fixture_holds() {
    let carrier = |src: &str| {
        let ast = lower(&crate::parse(src.as_bytes()));
        ast.iter().any(|(_, n)| matches!(n, Node::UnmodeledWrite { .. }))
    };
    for src in [
        "@@x &&= 1", "@@x += 1", "@@x ||= 1", "K &&= 1", "K += 1", "A::K &&= 1", "A::K += 1",
        "A::K ||= 1", "$g &&= 1", "$g += 1", "$g ||= 1", "@x &&= 1", "x in Integer", "x => y",
    ] {
        assert!(carrier(src), "expected an UnmodeledWrite for {src:?}");
    }
    // Owned variants, never the carrier. `x.f &&= 1` and `x.f += 1` are two
    // of the 19 (CallAndWrite, CallOperatorWrite); `lower_calls` has lowered
    // them to `AttrWrite` since rigor-rs#343 (PR #358). `a[i] += 1`
    // (IndexOperatorWrite) is not one of the 19: it is here as the `IndexWrite`
    // it has lowered to since rigor-rs#135 (PR #297).
    type Lowered = fn(&Node) -> bool;
    let owned: [(&str, Lowered); 6] = [
        ("alias new_m old_m", |n| matches!(n, Node::Alias { .. })),
        ("x.f &&= 1", |n| matches!(n, Node::AttrWrite { compound: Compound::And, .. })),
        ("x.f += 1", |n| matches!(n, Node::AttrWrite { compound: Compound::Op(_), .. })),
        ("a[i] += 1", |n| matches!(n, Node::IndexWrite { compound: Compound::Op(_), .. })),
        (":\"s#{x}\"", |n| matches!(n, Node::InterpolatedSymbol { .. })),
        ("begin; rescue; retry; end", |n| {
            matches!(n, Node::Statements { kind: StatementsKind::Jump(JumpKind::Retry), .. })
        }),
    ];
    for (src, lowered) in owned {
        let ast = lower(&crate::parse(src.as_bytes()));
        assert!(ast.iter().any(|(_, n)| lowered(n)), "unexpected lowering of {src:?}");
        assert!(!carrier(src), "unexpected UnmodeledWrite for {src:?}");
    }
}

/// rigor-rs#424: two `lower` calls mint distinct `uid`s even when the bytes
/// (and so the arena length) match. Memo tables keyed on the AST pointer
/// aliased a freed tree onto the next one of the same size.
#[test]
fn lowered_ast_uid_is_per_instance() {
    let a = lower(&crate::parse(b"1 + 1\n"));
    let b = lower(&crate::parse(b"1 + 1\n"));
    assert_ne!(a.uid(), b.uid());
    assert_eq!(a.uid(), a.clone().uid());
}


/// rigor-rs#424: a constant-path chain lowers in one iterative pass. Pin the
/// per-level `ConstantRead` fields — push order (base first, inner to outer),
/// lenient `name`, `dynamic_base`, `self_anchored`, `rooted` and span — to the
/// values the per-node helpers produced. Each row renders
/// `name|span-text|dynamic_base|self_anchored|rooted`.
#[test]
fn constant_path_chain_lowers_each_level_with_uniform_flags() {
    fn reads(src: &str) -> Vec<String> {
        let ast = lower(&crate::parse(src.as_bytes()));
        ast.iter()
            .filter_map(|(_, n)| match n {
                Node::ConstantRead {
                    name,
                    span,
                    dynamic_base,
                    self_anchored,
                    rooted,
                } => Some(format!(
                    "{name}|{}|{dynamic_base}|{self_anchored}|{rooted}",
                    &src[span.0..span.1]
                )),
                _ => None,
            })
            .collect()
    }
    let cases: [(&str, &[&str]); 6] = [
        // `A` lowers through the bare `ConstantReadNode` arm, `A::B` and
        // `A::B::C` through the path arm — all pushed before their outer
        // levels and carrying this chain's flags.
        (
            "A::B::C\n",
            &[
                "A|A|false|false|false",
                "A::B|A::B|false|false|false",
                "A::B::C|A::B::C|false|false|false",
            ],
        ),
        // `::A` has no parent: the whole chain is `rooted`.
        (
            "::A::B::C\n",
            &[
                "A|::A|false|false|true",
                "A::B|::A::B|false|false|true",
                "A::B::C|::A::B::C|false|false|true",
            ],
        ),
        // A `self` base anchors AND counts as dynamic (its strict name is
        // nil), so both flags hold at every level.
        (
            "self::X::Y\n",
            &[
                "X|self::X|true|true|false",
                "X::Y|self::X::Y|true|true|false",
            ],
        ),
        // A dynamic base renders leniently from the last constant segment.
        (
            "k::A::B\n",
            &["A|k::A|true|false|false", "A::B|k::A::B|true|false|false"],
        ),
        ("expr::B\n", &["B|expr::B|true|false|false"]),
        // A path under a call receiver lowers the same way.
        (
            "A::B::C.foo\n",
            &[
                "A|A|false|false|false",
                "A::B|A::B|false|false|false",
                "A::B::C|A::B::C|false|false|false",
            ],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(reads(src), want, "constant path lowering drifted for {src:?}");
    }
}

/// rigor-rs#709: `static_const` is the lowering's single syntactic sniff for
/// the reference's `static_class_name`: rootedness is not dynamic, while a
/// dynamic/self base or an unwrapped single-statement parentheses node is not
/// a static spelling.
#[test]
fn static_const_accepts_only_static_unparenthesised_spellings() {
    fn names(src: &str) -> Vec<String> {
        let ast = lower(&crate::parse(src.as_bytes()));
        ast.iter()
            .filter_map(|(id, _)| ast.static_const(id).map(|n| n.to_string()))
            .collect()
    }

    assert_eq!(names("A::B::C\n"), ["A", "A::B", "A::B::C"]);
    assert_eq!(names("::A::B\n"), ["A", "A::B"]);
    assert_eq!(names("k::A::B\n"), Vec::<String>::new());
    assert_eq!(names("self::A\n"), Vec::<String>::new());
    assert_eq!(names("(A)\n"), Vec::<String>::new());
    assert_eq!(names("x\n"), Vec::<String>::new());
}

#[test]
fn modifier_if_chain_lowers_each_link() {
    // rigor-rs#424: `1 if x if x…` is two Prism levels per link. Walking the
    // then-arm before noticing there is no `else` made `unconditional_exit`
    // quadratic; the chain must still lower one `If` per link.
    let n = 64;
    let src = format!("1{}\n", " if x".repeat(n));
    let ast = lower(&crate::parse(src.as_bytes()));
    let ifs = ast.iter().filter(|(_, node)| matches!(node, Node::If { .. })).count();
    assert_eq!(ifs, n, "modifier-if chain of {n} links");
}

#[test]
fn modifier_unless_chain_lowers_each_link() {
    let n = 64;
    let src = format!("1{}\n", " unless x".repeat(n));
    let ast = lower(&crate::parse(src.as_bytes()));
    let ifs = ast.iter().filter(|(_, node)| matches!(node, Node::If { .. })).count();
    assert_eq!(ifs, n, "modifier-unless chain of {n} links");
}

#[test]
fn if_else_both_return_still_lowers_both_arms() {
    // The subsequent-first short-circuit must not drop a real else slot:
    // both arms returning is still an unconditional exit of the `if`.
    let ast = lower(&crate::parse(b"if c\n  return 1\nelse\n  return 2\nend\n"));
    let (_, node) = ast
        .iter()
        .find(|(_, n)| matches!(n, Node::If { .. }))
        .expect("if must lower");
    match node {
        Node::If { then_body, else_body, is_unless, .. } => {
            assert!(!is_unless);
            assert!(!then_body.is_empty(), "then arm preserved");
            assert!(!else_body.is_empty(), "else arm preserved");
        }
        _ => unreachable!(),
    }
}

/// rigor-rs#943 — `ElementReadWidening.element_read_path` /
/// `positional_steps` / `index_step`: the steps a mutator's element-read
/// receiver chain selects, outermost first, keyed by the mutator's span.
#[test]
fn element_read_path_records_the_chain_steps() {
    use ElementReadStep as S;
    let path = |src: &str| -> Option<(String, Vec<ElementReadStep>)> {
        let ast = lower(&crate::parse(src.as_bytes()));
        // The mutator call is the statement after `b = …`.
        let span = ast
            .iter()
            .filter_map(|(_, n)| match n {
                Node::Call { method, span, .. } if crate::mutators::is_shape_mutator(method) => {
                    Some(*span)
                }
                _ => None,
            })
            .last()?;
        ast.element_read_path(span)
            .map(|(root, steps)| (root.to_string(), steps.to_vec()))
    };
    let b = |steps: Vec<ElementReadStep>| Some(("b".to_string(), steps));
    assert_eq!(path("b = 1\nb[0][1] << 2\n"), b(vec![S::Index(Some(0)), S::Index(Some(1))]));
    assert_eq!(path("b = 1\nb.first << 2\n"), b(vec![S::Index(Some(0))]));
    assert_eq!(path("b = 1\nb.last << 2\n"), b(vec![S::Index(Some(-1))]));
    assert_eq!(path("b = 1\nb[-2] << 2\n"), b(vec![S::Index(Some(-2))]));
    assert_eq!(
        path("b = 1\nb.dig(:a, \"k\", 0) << 2\n"),
        b(vec![S::Sym("a".into()), S::Str("k".into()), S::Index(Some(0))])
    );
    assert_eq!(path("b = 1\nb[:a].last << 2\n"), b(vec![S::Sym("a".into()), S::Index(Some(-1))]));
    // `index_step`'s `else` row: anything but an Integer/Symbol/String
    // literal is `:all`; a Bignum is a position no Tuple has.
    for src in [
        "b = 1\nk = 0\nb[k] << 2\n",
        "b = 1\nb[true] << 2\n",
        "b = 1\nb[0.0] << 2\n",
        "b = 1\nb[nil] << 2\n",
        "b = 1\nb[:\"a#{1}\"] << 2\n",
        "b = 1\nb[*[0]] << 2\n",
    ] {
        assert_eq!(path(src), b(vec![S::All]), "{src}");
    }
    assert_eq!(path("b = 1\nb[100000000000000000000] << 2\n"), b(vec![S::Index(None)]));
    // A block mutator still counts — the block is on the MUTATOR.
    assert_eq!(path("b = 1\nb[0].map! { |x| x }\n"), b(vec![S::Index(Some(0))]));
    // A literal-target `send` is the mutator it names
    // (`AliasMutationFloor.literal_send_target`).
    let send_path = |src: &str| {
        let ast = lower(&crate::parse(src.as_bytes()));
        let span = ast
            .iter()
            .filter_map(|(_, n)| match n {
                Node::Call { method, span, .. } if method.contains("send") => Some(*span),
                _ => None,
            })
            .last()?;
        ast.element_read_path(span).map(|(root, steps)| (root.to_string(), steps.to_vec()))
    };
    assert_eq!(send_path("b = 1\nb[0].send(:<<, 2)\n"), b(vec![S::Index(Some(0))]));
    assert_eq!(send_path("b = 1\nb.first.__send__(\"push\", 2)\n"), b(vec![S::Index(Some(0))]));
    assert_eq!(send_path("b = 1\nb[0].send(:size)\n"), None);
    assert_eq!(send_path("b = 1\nb[0].send(:<<, 2) { }\n"), None);
    // Not element reads: a block on a read step, `first(n)` / `last(n)`
    // (a sub-array), a bare `dig`, a multi-index slice, a parenthesised
    // step, a non-local root, and a block-local root.
    for src in [
        "b = 1\nb.first { 1 } << 2\n",
        "b = 1\nb.first(1) << 2\n",
        "b = 1\nb.dig << 2\n",
        "b = 1\nb[0, 1] << 2\n",
        "b = 1\n(b[0])[0] << 2\n",
        "b = 1\n(b)[0] << 2\n",
        "@b = 1\n@b[0] << 2\n",
        "b = 1\nb << 2\n",
        "[1].each { |b| b[0] << 2 }\n",
    ] {
        assert_eq!(path(src), None, "{src}");
    }
}


/// rigor-rs#280: an invalid-UTF-8 string literal keeps its exact bytes, so
/// two different invalid literals stay distinct (the lossy decode made both
/// `"\u{FFFD}"`); a valid literal carries none.
#[test]
fn string_literal_keeps_invalid_utf8_bytes() {
    let src = b"a = \"\\xFF\"\nb = \"\\xE3\\x81\"\nc = \"ok\"\n";
    let result = crate::parse(src);
    let ast = lower(&result);
    let lits: Vec<(String, Option<Vec<u8>>)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::StringLit { value, broken, .. } => {
                Some((value.clone(), broken.as_deref().map(<[u8]>::to_vec)))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        lits,
        vec![
            ("\u{FFFD}".to_string(), Some(vec![0xFF])),
            ("\u{FFFD}".to_string(), Some(vec![0xE3, 0x81])),
            ("ok".to_string(), None),
        ]
    );
}

/// rigor-rs#280: `{"\xFF" => 1, "\xFE" => 2}` has two distinct keys for
/// `flow.duplicate-hash-key`, each labelled as Ruby's `inspect` prints it.
#[test]
fn hash_literal_invalid_utf8_keys_stay_distinct() {
    let src = b"h = {\"\\xFF\" => 1, \"\\xFE\" => 2, \"\\xFF\" => 3}\n";
    let result = crate::parse(src);
    let ast = lower(&result);
    let keys: Vec<(HashKeyTag, String)> = ast
        .iter()
        .find_map(|(_, n)| match n {
            Node::HashLit { dup_keys, .. } => {
                Some(dup_keys.iter().map(|k| (k.tag.clone(), k.label.clone())).collect())
            }
            _ => None,
        })
        .expect("a hash literal");
    assert_eq!(
        keys,
        vec![
            (HashKeyTag::BrokenStr(vec![0xFF]), "\"\\xFF\"".to_string()),
            (HashKeyTag::BrokenStr(vec![0xFE]), "\"\\xFE\"".to_string()),
            (HashKeyTag::BrokenStr(vec![0xFF]), "\"\\xFF\"".to_string()),
        ]
    );
}

#[test]
fn string_lit_records_the_frozen_flag() {
    let ast = lower(&crate::parse(
        b"# frozen_string_literal: true\na = \"lit\"\nb = +\"chill\"\n",
    ));
    let frozen: Vec<(String, bool)> = ast
        .iter()
        .filter_map(|(_, n)| match n {
            Node::StringLit { value, frozen, .. } => Some((value.clone(), *frozen)),
            _ => None,
        })
        .collect();
    assert_eq!(
        frozen,
        vec![("lit".to_string(), true), ("chill".to_string(), true)]
    );
    // Without the magic comment a literal is not frozen.
    let ast = lower(&crate::parse(b"a = \"lit\"\n"));
    assert!(ast.iter().any(|(_, n)| matches!(
        n,
        Node::StringLit { value, frozen: false, .. } if value == "lit"
    )));
    // `+"chill"` is a `+@` call node (FrozenLocal declines it), not a bare
    // frozen String literal.
    let ast = lower(&crate::parse(b"b = +\"chill\"\n"));
    assert!(ast.iter().any(|(_, n)| matches!(
        n,
        Node::Call { method, .. } if method == "+@"
    )));
}

#[test]
fn call_hand_off_records_argument_shapes_and_block_pass() {
    let ast = lower(&crate::parse(
        b"a = b = c = d = e = f = 1\no.keep(a, *b, k: c, d:, **e, &f)\n",
    ));
    let (call_id, _) = ast
        .iter()
        .find(|(_, n)| matches!(n, Node::Call { method, .. } if method == "keep"))
        .expect("keep call");
    let hand = ast.hand_off(call_id).expect("hand-off record");
    assert_eq!(hand.kind, HandOffKind::Call);
    let mut got: Vec<(String, bool)> = hand
        .args
        .iter()
        .map(|arg| match ast.get(arg.node) {
            Node::LocalVariableRead { name, .. } => (name.clone(), arg.copied),
            other => panic!("expected local read, got {other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("a".into(), false),
            ("b".into(), true),
            ("c".into(), false),
            ("d".into(), false),
            ("e".into(), true),
        ]
    );
    let block_pass = hand.block_pass.expect("block pass");
    assert!(matches!(
        ast.get(block_pass),
        Node::LocalVariableRead { name, .. } if name == "f"
    ));
    got.clear();
}

#[test]
fn super_and_yield_hand_offs_record_their_arguments() {
    let ast = lower(&crate::parse(
        b"def f(a, b)\n  super(a, *b, k: a)\n  yield(a, k: a)\nend\n",
    ));
    let mut seen: Vec<(HandOffKind, Vec<(String, bool)>)> = Vec::new();
    for (id, _) in ast.iter() {
        if let Some(hand) = ast.hand_off(id) {
            let args = hand
                .args
                .iter()
                .map(|arg| match ast.get(arg.node) {
                    Node::LocalVariableRead { name, .. } => (name.clone(), arg.copied),
                    other => panic!("expected local read, got {other:?}"),
                })
                .collect();
            seen.push((hand.kind, args));
        }
    }
    assert_eq!(
        seen,
        vec![
            (
                HandOffKind::Super,
                vec![("a".into(), false), ("b".into(), true), ("a".into(), false)]
            ),
            (
                HandOffKind::Yield,
                vec![("a".into(), false), ("a".into(), false)]
            ),
        ]
    );
}
