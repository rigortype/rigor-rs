//! The pure type-level half of `AliasMutationFloor::BorrowedArguments`
//! (upstream #3628, v0.5.1
//! `lib/rigor/inference/alias_mutation_floor/borrowed_arguments.rb`): the
//! cheap gate that asks whether a call could have a shared argument, and the
//! argument-type rewrite that floors the shared ones.
//!
//! At the v0.4.9 pin the port does **not** port `shared_slots` or
//! `shared_arguments`: the reference's only caller is `expression_typer.rb`
//! `positional_correspondence` (`:1664–1670`), which binds a project `def`'s
//! parameters at the call argument's precise type — a path the port does not
//! have (`source_index/method_returns.rs:53–63`) — and `shared_slots` reads
//! `AliasMutationFloor::Facts` (`held`/`links`/`foreign`/`reach`) and slot
//! shapes the port's lowered AST does not carry. The flip obligation: when
//! callee-body argument binding (ADR-135 S5) lands, `shared_slots` and
//! `shared_arguments` (with the `Facts` and slot-shape lowering they need)
//! must land in that PR; the must-stay-silent row tests in `rigor-rules` are
//! the tripwire.
//!
//! `Node::Call.args` also flattens splat/keyword argument shapes (a `*expr`
//! lowers to a recovery carrier, a bare keyword hash to `Node::HashLit`
//! without per-splat ordering), so these helpers take an explicit [`Argument`]
//! shape view instead of reconstructing one from a lowered `Node::Call`. The
//! functions are the reference's type-level rewrite and are unit tested; they
//! have no production caller at the pin.

use std::collections::HashSet;

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::{Interner, ShapeKey, ShapeMember, Type, TypeId};

use crate::mutation_content::new_object_literal;
use crate::Typer;

/// One element of a bare keyword hash (Prism `KeywordHashNode#elements`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeywordElement {
    /// `key => value` / `key: value` (Prism `AssocNode`).
    Assoc { key: NodeId, value: NodeId },
    /// `**expr` (Prism `AssocSplatNode`).
    AssocSplat { value: NodeId },
}

impl KeywordElement {
    fn value_node(&self) -> NodeId {
        match self {
            KeywordElement::Assoc { value, .. }
            | KeywordElement::AssocSplat { value } => *value,
        }
    }
}

/// One call argument's shape: a plain positional value, a splat, or a bare
/// keyword hash. Mirrors the Prism argument node classes
/// `BorrowedArguments` branches on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Argument {
    /// A plain positional argument (not a splat, not a bare keyword hash).
    Value(NodeId),
    /// `*expr` (Prism `SplatNode`).
    Splat(NodeId),
    /// A bare keyword hash (Prism `KeywordHashNode`).
    Keyword(Vec<KeywordElement>),
}

/// `BorrowedArguments.sole_statement`: `node` without the parentheses around
/// a single expression. The port's lowering already unwraps a single-statement
/// `ParenthesesNode` to its inner node, so this is the identity on the
/// lowered AST; a multi-statement parens lowers to a `BeginRescue` carrier and
/// stays itself.
pub(crate) fn sole_statement(_ast: &LoweredAst, node: NodeId) -> NodeId {
    node
}

impl Typer<'_> {
    /// `BorrowedArguments.lone_value?`: an argument that is one slot by
    /// itself — no splat, and no keywords, each of which is a slot.
    pub(crate) fn lone_value(&self, argument: &Argument) -> bool {
        matches!(argument, Argument::Value(_))
    }

    /// `BorrowedArguments.borrow_candidate?`: whether the floor could change
    /// what `argument` binds — its type is one the floor changes
    /// ([`Self::borrowable`]) and it is not itself a literal, which is a new
    /// object no other slot holds. A splat asks (its elements are not typed
    /// yet); a keyword hash asks of each value.
    pub(crate) fn borrow_candidate(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        argument: &Argument,
        ty: TypeId,
    ) -> bool {
        match argument {
            Argument::Splat(_) => true,
            Argument::Keyword(elements) => {
                self.keyword_borrow_candidate(ast, interner, elements, ty)
            }
            Argument::Value(node) => {
                !new_object_literal(ast, *node) && self.borrowable(interner, ty)
            }
        }
    }

    /// `BorrowedArguments.keyword_borrow_candidate?`.
    pub(crate) fn keyword_borrow_candidate(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        elements: &[KeywordElement],
        ty: TypeId,
    ) -> bool {
        if elements
            .iter()
            .all(|element| self.literal_keyword(ast, element))
        {
            return false;
        }
        let Type::HashShape(members, _) = interner.get(ty) else {
            return self.borrowable(interner, ty);
        };
        members
            .iter()
            .any(|member| self.borrowable(interner, member.value))
    }

    /// `BorrowedArguments.literal_keyword?`: an `AssocNode` whose value is a
    /// new-object literal. An `AssocSplat` is not a literal keyword.
    pub(crate) fn literal_keyword(&self, ast: &LoweredAst, element: &KeywordElement) -> bool {
        matches!(
            element,
            KeywordElement::Assoc { value, .. } if new_object_literal(ast, *value)
        )
    }

    /// `BorrowedArguments.floor_shared_arguments`: `arg_types` with each
    /// shared argument at its [`Self::borrow_floor`]. A keyword hash takes
    /// [`Self::floor_shared_keywords`]; every other argument is floored when
    /// its node is in `shared`.
    pub(crate) fn floor_shared_arguments(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        arguments: &[Argument],
        arg_types: &[TypeId],
        shared: &HashSet<NodeId>,
    ) -> Vec<TypeId> {
        let mut floored = arg_types.to_vec();
        for (index, (argument, &ty)) in
            arguments.iter().zip(arg_types.iter()).enumerate()
        {
            match argument {
                Argument::Keyword(elements) => {
                    floored[index] = self.floor_shared_keywords(
                        ast, interner, elements, ty, shared,
                    );
                }
                Argument::Value(node) | Argument::Splat(node) => {
                    if shared.contains(node) {
                        floored[index] = self.borrow_floor(interner, ty);
                    }
                }
            }
        }
        floored
    }

    /// `BorrowedArguments.floor_shared_keywords`: the keyword shape `type`
    /// with the value of each shared keyword at its floor: a `k: a` pair by
    /// its key, and every value of a shared `**h`. Keywords that type as no
    /// shape (`k => a` under a key that is no literal) are floored whole when
    /// any value is shared.
    pub(crate) fn floor_shared_keywords(
        &self,
        ast: &LoweredAst,
        interner: &mut Interner,
        elements: &[KeywordElement],
        ty: TypeId,
        shared: &HashSet<NodeId>,
    ) -> TypeId {
        let (members, open) = match interner.get(ty) {
            Type::HashShape(members, open) => (members.clone(), *open),
            _ => {
                return if elements
                    .iter()
                    .any(|element| shared.contains(&element.value_node()))
                {
                    self.borrow_floor(interner, ty)
                } else {
                    ty
                };
            }
        };
        let keys = self.shared_keyword_keys(ast, interner, elements, &members, shared);
        if keys.is_empty() {
            return ty;
        }
        let values: Vec<TypeId> = members
            .iter()
            .map(|member| {
                if keys.contains(&member.key) {
                    self.borrow_floor(interner, member.value)
                } else {
                    member.value
                }
            })
            .collect();
        self.same_keys(interner, &members, open, &values)
    }

    /// `BorrowedArguments.shared_keyword_keys`: the keys of `type` whose
    /// keyword value is shared.
    pub(crate) fn shared_keyword_keys(
        &self,
        ast: &LoweredAst,
        interner: &Interner,
        elements: &[KeywordElement],
        members: &[ShapeMember],
        shared: &HashSet<NodeId>,
    ) -> Vec<ShapeKey> {
        let mut keys: Vec<ShapeKey> = Vec::new();
        for element in elements {
            match element {
                KeywordElement::Assoc { key, value } => {
                    if shared.contains(value) {
                        for key in self.shared_pair_keys(ast, *key, members) {
                            if !keys.contains(&key) {
                                keys.push(key);
                            }
                        }
                    }
                }
                KeywordElement::AssocSplat { value } => {
                    let sole = sole_statement(ast, *value);
                    // `**{ k: v }` — a braced hash literal with every element
                    // an assoc. The port's `HashLit.elements` is flat
                    // `[k, v, k, v, …]`; a literal with a `**` splat inside
                    // (`all_assoc: false`) loses its pair order in lowering and
                    // declines here (falls through to the node-identity test).
                    if let Node::HashLit {
                        elements: inner,
                        all_assoc: true,
                        keyword: false,
                        ..
                    } = ast.get(sole)
                    {
                        let inner_elements: Vec<KeywordElement> = inner
                            .chunks_exact(2)
                            .map(|pair| KeywordElement::Assoc {
                                key: pair[0],
                                value: pair[1],
                            })
                            .collect();
                        for key in self.shared_keyword_keys(
                            ast,
                            interner,
                            &inner_elements,
                            members,
                            shared,
                        ) {
                            if !keys.contains(&key) {
                                keys.push(key);
                            }
                        }
                    } else if shared.contains(value) {
                        for member in members {
                            if !keys.contains(&member.key) {
                                keys.push(member.key.clone());
                            }
                        }
                    }
                }
            }
        }
        keys
    }

    /// `BorrowedArguments.shared_pair_keys`: the keys of `type` a pair
    /// written with `key` may be — the one a literal Symbol or String key
    /// names, and every key for any other key expression (`k => a`).
    pub(crate) fn shared_pair_keys(
        &self,
        ast: &LoweredAst,
        key: NodeId,
        members: &[ShapeMember],
    ) -> Vec<ShapeKey> {
        match ast.get(key) {
            Node::SymbolLit { value, .. } => vec![ShapeKey::Sym(value.clone())],
            Node::StringLit {
                value,
                broken: None,
                ..
            } => vec![ShapeKey::Str(value.clone())],
            Node::StringLit {
                broken: Some(bytes),
                ..
            } => vec![ShapeKey::BrokenStr(bytes.to_vec())],
            _ => members.iter().map(|member| member.key.clone()).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigor_index::CoreIndex;
    use rigor_parse::{lower, parse};
    use rigor_types::{Algebra, Scalar, ShapeKey, ShapeMember};

    use crate::{SourceIndex, Typer};

    fn typer_for(src: &str) -> (CoreIndex, SourceIndex, LoweredAst, Interner) {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        (index, source, ast, Interner::new())
    }

    fn first_node(ast: &LoweredAst, pred: impl Fn(&Node) -> bool) -> NodeId {
        ast.iter()
            .find_map(|(id, node)| pred(node).then_some(id))
            .expect("node present")
    }

    fn local_read(ast: &LoweredAst, name: &str) -> NodeId {
        first_node(ast, |node| {
            matches!(node, Node::LocalVariableRead { name: n, .. } if n == name)
        })
    }

    #[test]
    fn borrow_floor_floors_a_literal_string_gradually() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let lit = i.intern(Type::Constant(Scalar::Str("r".into())));
        assert!(typer.borrowable(&i, lit));
        let floored = typer.borrow_floor(&mut i, lit);
        let untyped = i.untyped();
        let Type::Union(members) = i.get(floored) else {
            panic!(
                "a literal String floors gradually, got {}",
                rigor_types::display::describe(&i, floored)
            );
        };
        assert!(members.contains(&lit), "keeps the literal arm");
        assert!(members.contains(&untyped), "joins Dynamic[top]");
        assert!(
            !matches!(
                i.get(floored),
                Type::Nominal { class, .. }
                    if index.class_name_for_id(*class) == Some("String")
            ),
            "not the nominal String"
        );
        assert_eq!(typer.borrow_floor(&mut i, floored), floored, "idempotent");
    }

    #[test]
    fn borrow_floor_tuple_is_array_dynamic_without_an_outer_dynamic() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let one = i.int(1);
        let tuple = i.intern(Type::Tuple(vec![one]));
        assert!(typer.borrowable(&i, tuple));
        let floored = typer.borrow_floor(&mut i, tuple);
        let untyped = i.untyped();
        let (class, args) = match i.get(floored) {
            Type::Nominal { class, args } => (*class, args.clone()),
            _ => panic!(
                "a tuple floors to its Array carrier, got {}",
                rigor_types::display::describe(&i, floored)
            ),
        };
        assert_eq!(index.class_name_for_id(class), Some("Array"));
        assert_eq!(args, vec![untyped]);
        assert_eq!(typer.borrow_floor(&mut i, floored), floored, "idempotent");
    }

    #[test]
    fn floor_held_keeps_closed_and_open_hash_shape_keys_and_presence() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let one = i.int(1);
        let three = i.int(3);
        let held = i.intern(Type::Tuple(vec![one]));
        let members = vec![
            ShapeMember {
                key: ShapeKey::Sym("items".into()),
                value: held,
                optional: false,
            },
            ShapeMember {
                key: ShapeKey::Sym("age".into()),
                value: three,
                optional: true,
            },
        ];
        let untyped = i.untyped();
        for open in [false, true] {
            let shape = i.intern(Type::HashShape(members.clone(), open));
            assert!(typer.borrowable(&i, shape));
            let floored = typer.floor_held(&mut i, shape);
            let (out, out_open) = match i.get(floored) {
                Type::HashShape(out, out_open) => (out.clone(), *out_open),
                _ => panic!(
                    "floor_held keeps the hash shape, got {}",
                    rigor_types::display::describe(&i, floored)
                ),
            };
            assert_eq!(out_open, open, "open flag kept");
            assert_eq!(out.len(), 2, "keys kept");
            assert_eq!(out[0].key, ShapeKey::Sym("items".into()));
            assert!(!out[0].optional, "presence kept");
            assert_eq!(out[1].key, ShapeKey::Sym("age".into()));
            assert!(out[1].optional, "optional flag kept");
            assert_eq!(out[1].value, three, "non-borrowable value kept");
            let (class, args) = match i.get(out[0].value) {
                Type::Nominal { class, args } => (*class, args.clone()),
                _ => panic!(
                    "held tuple floored to its Array carrier, got {}",
                    rigor_types::display::describe(&i, out[0].value)
                ),
            };
            assert_eq!(index.class_name_for_id(class), Some("Array"));
            assert_eq!(args, vec![untyped]);
        }
        // An empty closed shape is a literal shape (borrowable), but
        // `floor_held` holds no value to floor.
        let empty = i.intern(Type::HashShape(Vec::new(), false));
        assert!(typer.borrowable(&i, empty));
        assert_eq!(typer.floor_held(&mut i, empty), empty);
    }

    #[test]
    fn borrow_floor_floors_a_nominal_type_argument_and_leaves_nominals_alone() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let string_class = index.class_id("String").expect("String");
        let array_class = index.class_id("Array").expect("Array");
        let hash_class = index.class_id("Hash").expect("Hash");
        let string_nominal = i.intern(Type::Nominal {
            class: string_class,
            args: Vec::new(),
        });
        let one = i.int(1);
        let held = i.intern(Type::Tuple(vec![one]));
        let hash = i.intern(Type::Nominal {
            class: hash_class,
            args: vec![string_nominal, held],
        });
        assert!(typer.borrowable(&i, hash));
        let floored = typer.borrow_floor(&mut i, hash);
        let (class, args) = match i.get(floored) {
            Type::Nominal { class, args } => (*class, args.clone()),
            _ => panic!(
                "Hash[String, [1]] keeps its nominal, got {}",
                rigor_types::display::describe(&i, floored)
            ),
        };
        assert_eq!(class, hash_class);
        assert_eq!(args[0], string_nominal, "non-borrowable arg kept");
        let untyped = i.untyped();
        let (array_class_id, array_args) = match i.get(args[1]) {
            Type::Nominal { class, args } => (*class, args.clone()),
            _ => panic!(
                "held type argument floored to Array, got {}",
                rigor_types::display::describe(&i, args[1])
            ),
        };
        assert_eq!(array_class_id, array_class);
        assert_eq!(array_args, vec![untyped]);

        let integer = i.intern(Type::Nominal {
            class: index.class_id("Integer").expect("Integer"),
            args: Vec::new(),
        });
        let array_integer = i.intern(Type::Nominal {
            class: array_class,
            args: vec![integer],
        });
        assert!(!typer.borrowable(&i, array_integer));
        assert_eq!(typer.borrow_floor(&mut i, array_integer), array_integer);
        let int_lit = i.int(1);
        assert_eq!(typer.borrow_floor(&mut i, int_lit), int_lit);
        assert_eq!(typer.borrow_floor(&mut i, string_nominal), string_nominal);
    }

    #[test]
    fn floor_held_is_member_wise_on_a_union_and_borrow_floor_is_idempotent() {
        let (index, source, _ast, mut i) = typer_for("nil");
        let typer = Typer::with_source(&index, &source);
        let lit = i.intern(Type::Constant(Scalar::Str("r".into())));
        let tuple = i.intern(Type::Tuple(vec![lit]));
        let integer = i.intern(Type::Nominal {
            class: index.class_id("Integer").expect("Integer"),
            args: Vec::new(),
        });
        let union = Algebra::union(&mut i, &[tuple, integer]);
        let held = typer.floor_held(&mut i, union);
        let expected_tuple = typer.borrow_floor(&mut i, lit);
        let expected_tuple = i.intern(Type::Tuple(vec![expected_tuple]));
        let expected = Algebra::union(&mut i, &[expected_tuple, integer]);
        assert_eq!(held, expected, "floor_held maps union members");

        let string_class = index.class_id("String").expect("String");
        let hash_class = index.class_id("Hash").expect("Hash");
        let shape = i.intern(Type::HashShape(
            vec![ShapeMember {
                key: ShapeKey::Sym("a".into()),
                value: tuple,
                optional: true,
            }],
            false,
        ));
        let string_nominal = i.intern(Type::Nominal {
            class: string_class,
            args: Vec::new(),
        });
        let hash = i.intern(Type::Nominal {
            class: hash_class,
            args: vec![string_nominal, tuple],
        });
        let one = i.int(1);
        let nil = i.nil();
        for sample in [lit, tuple, shape, hash, one, nil] {
            let floored = typer.borrow_floor(&mut i, sample);
            let again = typer.borrow_floor(&mut i, floored);
            assert_eq!(again, floored, "idempotent");
        }
    }

    #[test]
    fn borrowed_arguments_gates_follow_the_reference() {
        let (index, source, ast, mut i) =
            typer_for("a = [1]\nb = [2]\ntwice(a, b, *[a], k: a, z: 1)\n");
        let typer = Typer::with_source(&index, &source);
        let one = i.int(1);
        let tuple = i.intern(Type::Tuple(vec![one]));
        let integer = i.intern(Type::Nominal {
            class: index.class_id("Integer").expect("Integer"),
            args: Vec::new(),
        });
        let array_int = i.intern(Type::Nominal {
            class: index.class_id("Array").expect("Array"),
            args: vec![integer],
        });
        let a = local_read(&ast, "a");
        let b = local_read(&ast, "b");
        let value_a = Argument::Value(a);
        let splat_a = Argument::Splat(a);
        assert!(typer.lone_value(&value_a));
        assert!(!typer.lone_value(&splat_a));
        assert!(typer.borrow_candidate(&ast, &i, &value_a, tuple));
        assert!(!typer.borrow_candidate(&ast, &i, &value_a, array_int));
        assert!(typer.borrow_candidate(&ast, &i, &splat_a, tuple));

        // A literal argument is a new object no other slot holds.
        let array_lit = first_node(&ast, |node| matches!(node, Node::ArrayLit { .. }));
        assert!(new_object_literal(&ast, array_lit));
        assert!(!new_object_literal(&ast, a));
        assert!(!typer.borrow_candidate(
            &ast,
            &i,
            &Argument::Value(array_lit),
            tuple
        ));

        // A keyword hash with all literal values is no candidate; a shared
        // local value is.
        let hash_shape = i.intern(Type::HashShape(
            vec![
                ShapeMember {
                    key: ShapeKey::Sym("k".into()),
                    value: tuple,
                    optional: false,
                },
                ShapeMember {
                    key: ShapeKey::Sym("z".into()),
                    value: one,
                    optional: false,
                },
            ],
            false,
        ));
        let literal_elements = vec![KeywordElement::Assoc {
            key: first_node(&ast, |node| matches!(node, Node::IntegerLit { .. })),
            value: array_lit,
        }];
        assert!(typer.literal_keyword(&ast, &literal_elements[0]));
        assert!(!typer.keyword_borrow_candidate(
            &ast,
            &i,
            &literal_elements,
            hash_shape
        ));
        let shared_elements = vec![KeywordElement::Assoc {
            key: first_node(&ast, |node| matches!(node, Node::SymbolLit { .. })),
            value: a,
        }];
        assert!(!typer.literal_keyword(&ast, &shared_elements[0]));
        assert!(typer.keyword_borrow_candidate(
            &ast,
            &i,
            &shared_elements,
            hash_shape
        ));
        assert!(typer.borrow_candidate(
            &ast,
            &i,
            &Argument::Keyword(shared_elements),
            hash_shape
        ));

        // `floor_shared_arguments` floors a shared positional argument and
        // leaves the other alone.
        let shared: HashSet<NodeId> = [a].into_iter().collect();
        let args = [Argument::Value(a), Argument::Value(b)];
        let floored = typer.floor_shared_arguments(
            &ast,
            &mut i,
            &args,
            &[tuple, tuple],
            &shared,
        );
        assert_eq!(floored[0], typer.borrow_floor(&mut i, tuple));
        assert_eq!(floored[1], tuple);

        // A keyword shape floors only the shared pair's key and keeps the
        // other key and presence.
        let kw_elements = vec![KeywordElement::Assoc {
            key: first_node(&ast, |node| matches!(node, Node::SymbolLit { .. })),
            value: a,
        }];
        let floored = typer.floor_shared_arguments(
            &ast,
            &mut i,
            &[Argument::Keyword(kw_elements)],
            &[hash_shape],
            &shared,
        );
        let out = match i.get(floored[0]) {
            Type::HashShape(out, false) => out.clone(),
            _ => panic!(
                "keyword shape kept, got {}",
                rigor_types::display::describe(&i, floored[0])
            ),
        };
        assert_eq!(out.len(), 2);
        let expected = typer.borrow_floor(&mut i, tuple);
        assert_eq!(out[0].value, expected);
        assert_eq!(out[1].value, one);

        // A keyword hash that types as no shape floors whole when a value is
        // shared.
        let open_hash = i.intern(Type::HashShape(Vec::new(), true));
        let floored = typer.floor_shared_arguments(
            &ast,
            &mut i,
            &[Argument::Keyword(vec![KeywordElement::Assoc {
                key: first_node(&ast, |node| matches!(node, Node::SymbolLit { .. })),
                value: a,
            }])],
            &[open_hash],
            &shared,
        );
        assert_eq!(floored[0], open_hash);
        let bare_hash = i.intern(Type::Nominal {
            class: index.class_id("Hash").expect("Hash"),
            args: Vec::new(),
        });
        let floored = typer.floor_shared_arguments(
            &ast,
            &mut i,
            &[Argument::Keyword(vec![KeywordElement::Assoc {
                key: first_node(&ast, |node| matches!(node, Node::SymbolLit { .. })),
                value: a,
            }])],
            &[bare_hash],
            &shared,
        );
        assert_eq!(floored[0], typer.borrow_floor(&mut i, bare_hash));
    }
}
