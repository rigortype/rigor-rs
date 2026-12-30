//! The content-evidence half of `MutationWidening.widen_for_mutator`
//! (`reference/rigor/lib/rigor/inference/mutation_widening.rb`,
//! `content_join.rb`, `mutation_rejoin.rb`, `rewrite_mutation.rb`).
//!
//! The flat check env used to mint a BARE `Nominal[Array|Hash]` when a
//! literal `Tuple`/`HashShape` binding took an in-place mutation — the
//! reference's `widen_tuple` / `widen_hash_shape` mint carriers WITH the
//! seed's content (`Array[1]`, `Hash[Symbol, 1]`), and the content-adder
//! joins (`join_added_elements` / `join_added_pairs`) grow them with the
//! call's typed arguments plus the `gradual_floor` `Dynamic[top]` arm. The
//! bare carrier only ever cost message spelling (`for Hash` where the
//! reference says `for Hash[Dynamic[top] | Symbol, Dynamic[top] |
//! Integer]` — rigor-rs#771); minting the reference's args is also what
//! two branch edges with different stored content need to diverge the way
//! the reference's own carriers do.
//!
//! `arg_types` mirrors the reference's `arg_types:` keyword: `Option`
//! members carry `index_store_form`'s nil-splat mark (`a[i, *xs] = v`),
//! and an EMPTY slice is `NO_ARG_TYPES` — the joins then reproduce the
//! pre-join widening exactly, which is what every path that cannot type
//! the call's arguments (`widen_mutated_slot`, the nilable replay) asks
//! for.

use rigor_parse::ConstElementStep;
use rigor_types::{Algebra, Interner, Scalar, ShapeKey, ShapeMember, Type, TypeId};

use crate::folding::scalar_class;
use crate::Typer;

/// `MutationWidening::VALUE_REWRITING_MUTATORS` (`mutation_widening.rb:405`)
/// — mutators that can land a NEW value in an EXISTING slot, so a surviving
/// value pin is falsified along with the shape.
const VALUE_REWRITING_MUTATORS: &[&str] = &[
    "[]=",
    "fill",
    "map!",
    "collect!",
    "replace",
    "store",
    "merge!",
    "update",
    "transform_values!",
];

/// `ContentJoin::ARRAY_CONTENT_ADDERS` (`content_join.rb:30`) — the
/// element-INTRODUCING Array mutators.
const ARRAY_CONTENT_ADDERS: &[&str] = &[
    "<<", "push", "append", "prepend", "unshift", "concat", "insert", "[]=", "fill", "replace",
];

/// `ContentJoin::HASH_CONTENT_ADDERS` (`content_join.rb:36`) — `[]=` and
/// `store` store a key→value pair.
const HASH_CONTENT_ADDERS: &[&str] = &["[]=", "store"];

/// `UnknownStoreWidening::VALUE_PRESERVING`
/// (`unknown_store_widening.rb:58`) — mutators that only remove or reorder
/// what the receiver already holds. Read by the alias floor's
/// `gradual_content` fallback.
pub(crate) const VALUE_PRESERVING_MUTATORS: &[&str] = &[
    "pop",
    "shift",
    "delete",
    "delete_at",
    "delete_if",
    "reject!",
    "select!",
    "filter!",
    "keep_if",
    "clear",
    "compact!",
    "uniq!",
    "slice!",
    "sort!",
    "sort_by!",
    "reverse!",
    "rotate!",
    "shuffle!",
];

/// `RewriteMutation::REPLACED` (`rewrite_mutation.rb:29`): mutators that
/// rewrite EVERY value at the listed type-argument positions — the position
/// becomes `Dynamic[top]` outright, the seed's evidence gone.
fn rewrite_replaced(class_name: &str, method: &str) -> &'static [usize] {
    match (class_name, method) {
        ("Array", "map!" | "collect!" | "flatten!" | "replace") => &[0],
        ("Set", "map!" | "collect!" | "flatten!" | "replace") => &[0],
        ("Hash", "transform_keys!") => &[0],
        ("Hash", "transform_values!") => &[1],
        ("Hash", "replace") => &[0, 1],
        _ => &[],
    }
}

/// `RewriteMutation::JOINED` (`rewrite_mutation.rb:38`): mutators that
/// store values nothing describes BESIDE values they may keep — the
/// position joins `Dynamic[top]` and keeps the seed's own arms.
fn rewrite_joined(class_name: &str, method: &str) -> &'static [usize] {
    match (class_name, method) {
        ("Array", "fill") => &[0],
        ("Hash", "merge!" | "update") => &[0, 1],
        _ => &[],
    }
}

/// `RewriteMutation.values_mode` (`rewrite_mutation.rb:152`): `:keep` when
/// `method` rewrites the carrier's VALUE position (an Array's element, a
/// Hash's value) — a closed claim beside the gradual arm is exactly what a
/// hand-written signature rejects, so the pinning survives the widening.
fn rewrite_keeps_values(class_name: &str, method: &str) -> bool {
    let pos = if class_name == "Hash" { 1 } else { 0 };
    rewrite_replaced(class_name, method).contains(&pos)
        || rewrite_joined(class_name, method).contains(&pos)
}

/// How `a[…] = v` stores its value (`ContentJoin.index_store_form`).
pub(crate) enum IndexStoreForm {
    /// `a[i, n] = v` / `a[range] = v` — the value's ELEMENTS land.
    Splice,
    /// `a[i] = v` — the value itself is one stored element.
    Element,
    /// The store may be either form (unclassifiable index, splat).
    Either,
}

impl Typer<'_> {
    /// `Type::Combinator.nominal_of` through the core index.
    pub(crate) fn nominal_args(
        &self,
        interner: &mut Interner,
        class_name: &str,
        args: Vec<TypeId>,
    ) -> Option<TypeId> {
        let class = self.index.class_id(class_name)?;
        Some(interner.intern(Type::Nominal { class, args }))
    }

    /// `Combinator.union` over a non-empty member list — `union(*types)`.
    pub(crate) fn content_union(&self, interner: &mut Interner, members: &[TypeId]) -> TypeId {
        Algebra::union(interner, members)
    }

    /// `Combinator.untyped` — `Dynamic[top]`.
    fn content_untyped(&self, interner: &mut Interner) -> TypeId {
        interner.untyped()
    }

    // ----------------------------------------------------------------
    // widen_tuple / widen_hash_shape — the literal-carrier mints.
    // ----------------------------------------------------------------

    /// `MutationWidening.widen_tuple` (`mutation_widening.rb:709`):
    /// `Tuple[A, B]` → `Nominal[Array, [union(A, B)]]`; under `values:
    /// :widen` each element's value pin widens to its class nominal; an
    /// empty tuple carries the `untyped` element bound.
    fn widen_tuple_args(
        &self,
        interner: &mut Interner,
        elems: &[TypeId],
        keep_values: bool,
    ) -> Vec<TypeId> {
        let element = if elems.is_empty() {
            self.content_untyped(interner)
        } else {
            let mapped: Vec<TypeId> = elems
                .iter()
                .map(|&e| {
                    if keep_values {
                        e
                    } else {
                        self.widen_value_pinned(e, interner)
                    }
                })
                .collect();
            self.content_union(interner, &mapped)
        };
        vec![element]
    }

    /// `MutationWidening.widen_hash_shape` (`mutation_widening.rb:729`):
    /// closed `HashShape` → `Nominal[Hash, [Kunion, Vunion]]`. An empty or
    /// OPEN shape degrades to a fully-untyped `Hash`: an unseen key may hold
    /// any value (or the default an opened shape reads), which the known
    /// values cannot bound. Values widen their pinning exactly as
    /// [`Self::widen_tuple_args`]' elements do.
    fn widen_hash_shape_args(
        &self,
        interner: &mut Interner,
        members: &[ShapeMember],
        open: bool,
        keep_values: bool,
    ) -> Vec<TypeId> {
        if members.is_empty() || open {
            let u = self.content_untyped(interner);
            return vec![u, u];
        }
        let keys: Vec<ShapeKey> = members.iter().map(|m| m.key.clone()).collect();
        let key_t = self.key_union_for(interner, &keys);
        let values: Vec<TypeId> = members
            .iter()
            .map(|m| {
                if keep_values {
                    m.value
                } else {
                    self.widen_value_pinned(m.value, interner)
                }
            })
            .collect();
        let value_t = self.content_union(interner, &values);
        vec![key_t, value_t]
    }

    /// `ContentJoin.key_union_for` (`content_join.rb:510`): Symbol /
    /// String / Integer / Float keys widen to their class nominal; `true` /
    /// `false` / `nil` keep their constant carrier. A `ShapeKey::Other`
    /// names nothing — the reference maps `key.class.name`, and this seam
    /// cannot name the key's runtime class either.
    pub(crate) fn key_union_for(
        &self,
        interner: &mut Interner,
        keys: &[ShapeKey],
    ) -> TypeId {
        let mut carriers: Vec<TypeId> = Vec::new();
        for key in keys {
            let t = match key {
                ShapeKey::Bool(true) => Some(interner.true_()),
                ShapeKey::Bool(false) => Some(interner.false_()),
                ShapeKey::Nil => Some(interner.nil()),
                ShapeKey::Sym(_) => self
                    .index
                    .class_id("Symbol")
                    .map(|class| interner.intern(Type::Nominal { class, args: vec![] })),
                ShapeKey::Str(_) | ShapeKey::BrokenStr(_) => self
                    .index
                    .class_id("String")
                    .map(|class| interner.intern(Type::Nominal { class, args: vec![] })),
                ShapeKey::Int(_) | ShapeKey::BigInt(_) => self
                    .index
                    .class_id("Integer")
                    .map(|class| interner.intern(Type::Nominal { class, args: vec![] })),
                ShapeKey::Float(_) => self
                    .index
                    .class_id("Float")
                    .map(|class| interner.intern(Type::Nominal { class, args: vec![] })),
                ShapeKey::Other => None,
            };
            if let Some(t) = t {
                if !carriers.contains(&t) {
                    carriers.push(t);
                }
            }
        }
        self.content_union(interner, &carriers)
    }

    /// One `ShapeKey` as its `key_union_for` singleton carrier — the key
    /// half a `[]=` store's `arg_types` pair mints when the target's
    /// literal key is known.
    pub(crate) fn shape_key_carrier(
        &self,
        interner: &mut Interner,
        key: &ShapeKey,
    ) -> TypeId {
        self.key_union_for(interner, std::slice::from_ref(key))
    }

    // ----------------------------------------------------------------
    // Content evidence — the types a call's arguments put in.
    // ----------------------------------------------------------------

    /// `MutationWidening.value_pin_widened` (`mutation_widening.rb:678`):
    /// `widen_value_pinned` memberwise, then `shape_erased` — a stored
    /// literal collection joins as `Array[untyped]` / `Hash[untyped,
    /// untyped]`, not its shape.
    fn value_pin_widened_list(
        &self,
        interner: &mut Interner,
        types: &[TypeId],
    ) -> Vec<TypeId> {
        types
            .iter()
            .map(|&t| {
                let w = self.widen_value_pinned(t, interner);
                self.shape_erased(w, interner)
            })
            .collect()
    }

    /// `MutationWidening.shape_erased` (`mutation_widening.rb:695`).
    fn shape_erased(&self, ty: TypeId, interner: &mut Interner) -> TypeId {
        match interner.get(ty) {
            Type::Tuple(elems) => {
                let args = self.widen_tuple_args(interner, &elems.clone(), false);
                self.nominal_args(interner, "Array", args)
                    .unwrap_or(ty)
            }
            Type::HashShape(members, open) => {
                let args = self.widen_hash_shape_args(interner, &members.clone(), *open, false);
                self.nominal_args(interner, "Hash", args).unwrap_or(ty)
            }
            _ => ty,
        }
    }

    /// `ContentJoin.array_added_elements` (`content_join.rb:60`): the
    /// element types `method`'s `arg_types` introduce into an Array.
    fn array_added_elements(
        &self,
        interner: &mut Interner,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> Vec<TypeId> {
        if arg_types.is_empty() {
            return Vec::new();
        }
        match method {
            "concat" | "replace" => arg_types
                .iter()
                .flatten()
                .flat_map(|&t| self.collection_element_types(interner, t))
                .collect(),
            "insert" => arg_types.iter().skip(1).flatten().copied().collect(),
            "[]=" => match self.index_store_form(interner, arg_types) {
                IndexStoreForm::Splice => arg_types
                    .last()
                    .copied().flatten()
                    .map(|v| self.splice_stored_elements(interner, v))
                    .unwrap_or_default(),
                IndexStoreForm::Either => {
                    let mut out: Vec<TypeId> = arg_types.last().copied().flatten().into_iter().collect();
                    if let Some(v) = arg_types.last().copied().flatten() {
                        out.extend(self.splice_stored_elements(interner, v));
                    }
                    out
                }
                IndexStoreForm::Element => {
                    arg_types.last().copied().flatten().into_iter().collect()
                }
            },
            "fill" => {
                if arg_types.len() == 1 {
                    arg_types.iter().flatten().copied().collect()
                } else {
                    Vec::new()
                }
            }
            "<<" | "push" | "append" | "prepend" | "unshift" => {
                arg_types.iter().flatten().copied().collect()
            }
            _ => Vec::new(),
        }
    }

    /// `ContentJoin.index_store_form` (`content_join.rb:320`) over typed
    /// `[]=` arguments — the leading (index) positions carry the reference's
    /// splat `nil` mark as `None`.
    fn index_store_form(
        &self,
        interner: &Interner,
        arg_types: &[Option<TypeId>],
    ) -> IndexStoreForm {
        let leading = &arg_types[..arg_types.len().saturating_sub(1)];
        let definite: Vec<TypeId> = leading.iter().flatten().copied().collect();
        if definite.len() >= 2 {
            return IndexStoreForm::Splice;
        }
        if definite.is_empty() {
            return IndexStoreForm::Either;
        }
        if definite.len() == leading.len() {
            return self.single_index_form(interner, definite[0]);
        }
        if self.coll_range_index(interner, definite[0]) {
            IndexStoreForm::Splice
        } else {
            IndexStoreForm::Either
        }
    }

    /// `ContentJoin.single_index_form` (`content_join.rb:346`).
    fn single_index_form(&self, interner: &Interner, index_ty: TypeId) -> IndexStoreForm {
        let members = Self::content_members(interner, index_ty);
        if members
            .iter()
            .all(|&m| self.coll_definite_range(interner, m))
        {
            return IndexStoreForm::Splice;
        }
        if members
            .iter()
            .all(|&m| !self.coll_could_be_range(interner, m))
        {
            return IndexStoreForm::Element;
        }
        IndexStoreForm::Either
    }

    /// `ContentJoin.splice_stored_elements` (`content_join.rb:411`) — the
    /// element types a splice RHS puts in: a `Tuple`'s elements, an
    /// `Array` nominal's type args (a bare `Array`'s unknown elements),
    /// a definite Array subclass's unknown elements, or the member itself
    /// beside a `Dynamic[top]` arm for the `to_ary` coercion nothing can
    /// rule out.
    fn splice_stored_elements(&self, interner: &mut Interner, value_ty: TypeId) -> Vec<TypeId> {
        let mut out = Vec::new();
        for member in Self::content_members(interner, value_ty) {
            let mut base = member;
            while let Type::Refined { base: b, .. } | Type::Difference { base: b, .. } =
                interner.get(base)
            {
                base = *b;
            }
            match interner.get(base) {
                Type::Tuple(elems) => out.extend(elems.clone()),
                Type::Nominal { class, args } => {
                    if self.index.class_name_for_id(*class) == Some("Array") {
                        if args.is_empty() {
                            out.push(self.content_untyped(interner));
                        } else {
                            out.extend(args.clone());
                        }
                    } else if self.is_array_subclass(*class) {
                        out.push(self.content_untyped(interner));
                    } else {
                        out.push(member);
                        out.push(self.content_untyped(interner));
                    }
                }
                _ => {
                    out.push(member);
                    out.push(self.content_untyped(interner));
                }
            }
        }
        out
    }

    /// `ContentJoin.collection_element_types` (`content_join.rb:454`).
    fn collection_element_types(&self, interner: &Interner, ty: TypeId) -> Vec<TypeId> {
        match interner.get(ty) {
            Type::Tuple(elems) => elems.clone(),
            Type::Nominal { class, args }
                if self.index.class_name_for_id(*class) == Some("Array") =>
            {
                args.clone()
            }
            Type::Union(members) => members
                .clone()
                .iter()
                .flat_map(|&m| self.collection_element_types(interner, m))
                .collect(),
            Type::Difference { base, .. } => {
                let base = *base;
                self.collection_element_types(interner, base)
            }
            _ => Vec::new(),
        }
    }

    /// `ContentJoin.hash_shape_key_values` (`content_join.rb:471`):
    /// `[keys, values]` evidence from a Hash-ish carrier. An open shape adds
    /// an untyped arm to BOTH sides — an unseen key and its value are not
    /// bounded by the known pairs (`content_join.rb:479`).
    fn hash_shape_key_values(&self, interner: &mut Interner, ty: TypeId) -> (Vec<TypeId>, Vec<TypeId>) {
        match interner.get(ty) {
            Type::HashShape(members, open) => {
                let open = *open;
                if members.is_empty() && !open {
                    (Vec::new(), Vec::new())
                } else {
                    let members = members.clone();
                    let keys: Vec<ShapeKey> = members.iter().map(|m| m.key.clone()).collect();
                    let mut ks = if keys.is_empty() {
                        Vec::new()
                    } else {
                        vec![self.key_union_for(interner, &keys)]
                    };
                    let mut vs: Vec<TypeId> = members.iter().map(|m| m.value).collect();
                    if open {
                        let u = self.content_untyped(interner);
                        ks.push(u);
                        vs.push(u);
                    }
                    (ks, vs)
                }
            }
            Type::Nominal { class, args }
                if self.index.class_name_for_id(*class) == Some("Hash")
                    && args.len() == 2 =>
            {
                (vec![args[0]], vec![args[1]])
            }
            Type::Union(members) => {
                let mut ks = Vec::new();
                let mut vs = Vec::new();
                for &m in &members.clone() {
                    let (mk, mv) = self.hash_shape_key_values(interner, m);
                    ks.extend(mk);
                    vs.extend(mv);
                }
                (ks, vs)
            }
            Type::Difference { base, .. } => {
                let base = *base;
                self.hash_shape_key_values(interner, base)
            }
            _ => (Vec::new(), Vec::new()),
        }
    }

    /// `ContentJoin.union_members` — the union's arms or the type itself.
    fn content_members(interner: &Interner, ty: TypeId) -> Vec<TypeId> {
        match interner.get(ty) {
            Type::Union(members) => members.clone(),
            _ => vec![ty],
        }
    }

    // ----------------------------------------------------------------
    // Seed-admissibility — the straight-line join's signature gate.
    // ----------------------------------------------------------------

    /// `ContentJoin.admissible_evidence` (`content_join.rb:277`): `added`
    /// with every member the seed's class set does not admit replaced by
    /// `Dynamic[top]`. A seed carrying nothing to contradict — empty, or a
    /// `Dynamic` member — admits everything.
    fn admissible_evidence(
        &self,
        interner: &mut Interner,
        seed_members: &[TypeId],
        added: &[TypeId],
    ) -> Vec<TypeId> {
        let members: Vec<TypeId> = seed_members
            .iter()
            .flat_map(|&m| Self::content_members(interner, m))
            .collect();
        if members.is_empty()
            || members
                .iter()
                .any(|&m| matches!(interner.get(m), Type::Dynamic(_)))
        {
            return added.to_vec();
        }
        let classes: Vec<String> = members
            .iter()
            .filter_map(|&m| self.evidence_class(interner, m).map(str::to_string))
            .collect();
        added
            .iter()
            .flat_map(|&ty| {
                Self::content_members(interner, ty)
                    .into_iter()
                    .map(|m| match self.evidence_class(interner, m) {
                        Some(c) if classes.iter().any(|k| k == c) => m,
                        _ => self.content_untyped(interner),
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// `ContentJoin.evidence_class` (`content_join.rb:301`): the class name
    /// a carrier commits its values to — `nil` when it commits to none,
    /// which is never admitted.
    fn evidence_class<'a>(&'a self, interner: &'a Interner, ty: TypeId) -> Option<&'a str> {
        match interner.get(ty) {
            Type::Nominal { class, .. } => self.index.class_name_for_id(*class),
            Type::Constant(s) => Some(scalar_class(s)),
            Type::Tuple(_) => Some("Array"),
            Type::HashShape(_, _) => Some("Hash"),
            _ => None,
        }
    }

    // ----------------------------------------------------------------
    // The joins — join_added_elements / join_added_pairs.
    // ----------------------------------------------------------------

    /// `MutationWidening.gradual_floor` (`mutation_widening.rb:578`): a
    /// straight-line join may never CLOSE the parameter it contributes to —
    /// every admissible list takes a `Dynamic[top]` arm.
    fn gradual_floor(&self, interner: &mut Interner, mut types: Vec<TypeId>) -> Vec<TypeId> {
        types.push(self.content_untyped(interner));
        types
    }

    /// `ContentJoin.join_array_content` (`content_join.rb:116`): the
    /// continuation `Array` carrier from the widened pre-state and the
    /// appended element types. The `with_residue` half is elided — every
    /// caller here passes a `Nominal[Array]` pre-state, whose residue is
    /// empty by construction.
    fn join_array_content(
        &self,
        interner: &mut Interner,
        pre_state: TypeId,
        added_elements: &[TypeId],
    ) -> TypeId {
        let mut elements = self.collection_element_types(interner, pre_state);
        elements.extend(added_elements.iter().copied());
        let element_t = if elements.is_empty() {
            self.content_untyped(interner)
        } else {
            self.content_union(interner, &elements)
        };
        self.nominal_args(interner, "Array", vec![element_t])
            .unwrap_or(pre_state)
    }

    /// `ContentJoin.join_hash_content` (`content_join.rb:127`): the
    /// continuation `Hash[K, V]` carrier — the seed's key and value arms
    /// survive beside the stored pairs'.
    fn join_hash_content(
        &self,
        interner: &mut Interner,
        pre_state: TypeId,
        added_pairs: &[(TypeId, TypeId)],
    ) -> TypeId {
        let (mut keys, mut values) = self.hash_shape_key_values(interner, pre_state);
        keys.extend(added_pairs.iter().map(|p| p.0));
        values.extend(added_pairs.iter().map(|p| p.1));
        let key_t = if keys.is_empty() {
            self.content_untyped(interner)
        } else {
            self.content_union(interner, &keys)
        };
        let value_t = if values.is_empty() {
            self.content_untyped(interner)
        } else {
            self.content_union(interner, &values)
        };
        self.nominal_args(interner, "Hash", vec![key_t, value_t])
            .unwrap_or(pre_state)
    }

    /// `RewriteMutation.arm` (`rewrite_mutation.rb:54`): `carrier` with
    /// each position `method` rewrites made gradual — replaced for a
    /// `REPLACED` name, joined for a `JOINED` one.
    fn rewrite_arm(&self, interner: &mut Interner, carrier: TypeId, method: &str) -> TypeId {
        let Type::Nominal { class, args } = interner.get(carrier) else {
            return carrier;
        };
        if args.is_empty() {
            return carrier;
        }
        let Some(name) = self.index.class_name_for_id(*class) else {
            return carrier;
        };
        let replaced = rewrite_replaced(name, method);
        let joined = rewrite_joined(name, method);
        if replaced.is_empty() && joined.is_empty() {
            return carrier;
        }
        let class = *class;
        let args = args.clone();
        let u = self.content_untyped(interner);
        let new_args: Vec<TypeId> = args
            .iter()
            .enumerate()
            .map(|(i, &a)| {
                if replaced.contains(&i) {
                    u
                } else if joined.contains(&i) {
                    self.content_union(interner, &[a, u])
                } else {
                    a
                }
            })
            .collect();
        interner.intern(Type::Nominal {
            class,
            args: new_args,
        })
    }

    /// `MutationWidening.join_added_elements` (`mutation_widening.rb:539`):
    /// join the mutator's own argument evidence into the already-widened
    /// Array carrier — value-pin widened, seed-admitted, gradual-floored.
    ///
    /// `seed_elements` is the PRE-STATE literal's element list, not the
    /// widened carrier's: `[]` and `[x]` on untyped `x` must widen to the
    /// same `Array[Dynamic[top]]`, and only the literal distinguishes "no
    /// evidence" from "one slot holds something unknown".
    fn join_added_elements(
        &self,
        interner: &mut Interner,
        widened: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
        seed_elements: &[TypeId],
    ) -> TypeId {
        let widened = self.rewrite_arm(interner, widened, method);
        if !ARRAY_CONTENT_ADDERS.contains(&method) {
            return widened;
        }
        let raw_added = self.array_added_elements(interner, method, arg_types);
        let added = self.value_pin_widened_list(interner, &raw_added);
        if added.is_empty() && arg_types.is_empty() {
            return widened;
        }
        let admitted = if added.is_empty() {
            Vec::new()
        } else {
            self.admissible_evidence(interner, seed_elements, &added)
        };
        let floored = self.gradual_floor(interner, admitted);
        self.join_array_content(interner, widened, &floored)
    }

    /// `MutationWidening.join_added_pairs` (`mutation_widening.rb:585`): the
    /// Hash-side twin — `[]=`/`store` join the stored key and value into
    /// `Hash[K, V]`, each admitted against its OWN side's seed evidence.
    ///
    /// `admitted_union` (`mutation_widening.rb:610`): a `Hash` pair has a
    /// single slot per side, so the admissible list folds to a union and
    /// takes the same `gradual_floor` the element side takes.
    fn join_added_pairs(
        &self,
        interner: &mut Interner,
        widened: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
        seed_keys: &[TypeId],
        seed_values: &[TypeId],
    ) -> TypeId {
        let widened = self.rewrite_arm(interner, widened, method);
        if !HASH_CONTENT_ADDERS.contains(&method) || arg_types.len() < 2 {
            return widened;
        }
        let key_arg = arg_types[0].unwrap_or_else(|| self.content_untyped(interner));
        let value_arg = arg_types[arg_types.len() - 1].unwrap_or_else(|| self.content_untyped(interner));
        let pair = self.value_pin_widened_list(interner, &[key_arg, value_arg]);
        if pair.len() != 2 {
            return widened;
        }
        let key_admitted = self.admissible_evidence(interner, seed_keys, &[pair[0]]);
        let key_floored = self.gradual_floor(interner, key_admitted);
        let key = self.content_union(interner, &key_floored);
        let value_admitted = self.admissible_evidence(interner, seed_values, &[pair[1]]);
        let value_floored = self.gradual_floor(interner, value_admitted);
        let value = self.content_union(interner, &value_floored);
        self.join_hash_content(interner, widened, &[(key, value)])
    }

    // ----------------------------------------------------------------
    // MutationRejoin — the already-widened carrier's second store.
    // ----------------------------------------------------------------

    /// `MutationRejoin.gradual_parameter?` (`mutation_rejoin.rb:274`): a
    /// parameter carrying a `Dynamic` arm — the carrier this seam (or a
    /// declaration) already opened.
    fn gradual_parameter(&self, interner: &Interner, ty: TypeId) -> bool {
        Self::content_members(interner, ty)
            .iter()
            .any(|&m| matches!(interner.get(m), Type::Dynamic(_)))
    }

    /// `MutationRejoin.regrowable_carrier?` (`mutation_rejoin.rb:131`): an
    /// `Array`/`Hash` nominal whose parameter already carries a gradual
    /// arm — a PRECISE nominal is refused (the `widen_precise_array` /
    /// `:synthesised` halves the port declines: `Array[E]` under a store
    /// keeps `E` here where the reference re-grows it with a floor — a
    /// message-and-coverage residual, never a wrong claim).
    fn regrowable_carrier(&self, interner: &Interner, ty: TypeId) -> bool {
        let Type::Nominal { class, args } = interner.get(ty) else {
            return false;
        };
        if !matches!(self.index.class_name_for_id(*class), Some("Array" | "Hash")) {
            return false;
        }
        args.iter().any(|&a| self.gradual_parameter(interner, a))
    }

    /// `MutationRejoin.keep_precise_parameters` (`mutation_rejoin.rb:64`):
    /// re-grow only the parameters that were already gradual — a `Hash`
    /// can carry one gradual and one PROVED parameter (`Hash.new(0)`'s
    /// `Hash[Dynamic[top], Integer]`), and the precise side stands.
    fn keep_precise_parameters(
        &self,
        interner: &mut Interner,
        pre_state: TypeId,
        rejoined: TypeId,
    ) -> TypeId {
        let (
            Type::Nominal {
                class: pre_class,
                args: pre_args,
            },
            Type::Nominal {
                class: re_class,
                args: re_args,
            },
        ) = (interner.get(pre_state), interner.get(rejoined))
        else {
            return rejoined;
        };
        if pre_args.len() != re_args.len() {
            return rejoined;
        }
        let pre_args = pre_args.clone();
        let re_args = re_args.clone();
        let class = *re_class;
        let _ = pre_class;
        let args: Vec<TypeId> = pre_args
            .iter()
            .zip(re_args.iter())
            .map(|(&prior, &re)| {
                if self.gradual_parameter(interner, prior) {
                    re
                } else {
                    prior
                }
            })
            .collect();
        interner.intern(Type::Nominal { class, args })
    }

    /// `MutationRejoin.pinned_evidence` (`mutation_rejoin.rb:113`): the
    /// carrier's VALUE-PINNED arms — the claim a literal seed made, which
    /// `admissible_evidence` gates added members against on a re-opened
    /// carrier.
    fn pinned_evidence(&self, interner: &Interner, members: &[TypeId]) -> Vec<TypeId> {
        members
            .iter()
            .flat_map(|&m| Self::content_members(interner, m))
            .filter(|&m| matches!(interner.get(m), Type::Constant(_)))
            .collect()
    }

    /// `MutationRejoin.widen_nominal` (`mutation_rejoin.rb:34`) — the
    /// ordinary (non-synthesised, non-precise) arm: re-open a carrier this
    /// seam already widened once so the SECOND and later stores into the
    /// same collection are seen. `nil` when the re-join changed nothing, so
    /// a non-adder on an already-widened carrier does not rebind.
    pub(crate) fn rejoin_nominal(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
        synthesised: bool,
    ) -> Option<TypeId> {
        let Type::Nominal { class, .. } = interner.get(ty) else {
            return None;
        };
        let class_name = self.index.class_name_for_id(*class)?;
        if synthesised
            && matches!(class_name, "Array" | "Hash")
            && (self.synthesised_carrier(interner, ty)
                || self.partially_gradual_hash(interner, ty))
        {
            return self.widen_synthesised(interner, ty, class_name, method, arg_types);
        }
        if self.precise_array(interner, ty) {
            return self.widen_precise_array(interner, ty, method, arg_types);
        }
        if !matches!(class_name, "Array" | "Hash") || !self.regrowable_carrier(interner, ty) {
            return None;
        }
        let keep = !VALUE_REWRITING_MUTATORS.contains(&method)
            || rewrite_keeps_values(class_name, method);
        let pre_state = if keep {
            ty
        } else {
            self.value_pin_widened_args(interner, ty)
        };
        let rejoined = match class_name {
            "Array" => {
                if !crate::ARRAY_MUTATORS.contains(&method) {
                    return None;
                }
                let seed = self.pinned_evidence(
                    interner,
                    &self.collection_element_types(interner, pre_state),
                );
                self.join_added_elements(interner, pre_state, method, arg_types, &seed)
            }
            "Hash" => {
                if !crate::HASH_MUTATORS.contains(&method) {
                    return None;
                }
                let (sk, sv) = self.hash_shape_key_values(interner, pre_state);
                let seed_k = self.pinned_evidence(interner, &sk);
                let seed_v = self.pinned_evidence(interner, &sv);
                self.join_added_pairs(interner, pre_state, method, arg_types, &seed_k, &seed_v)
            }
            _ => return None,
        };
        let rejoined = self.keep_precise_parameters(interner, pre_state, rejoined);
        let rejoined = self.rewrite_arm(interner, rejoined, method);
        (rejoined != ty).then_some(rejoined)
    }

    /// `MutationRejoin.synthesised_carrier?` (`mutation_rejoin.rb:138`).
    fn synthesised_carrier(&self, interner: &Interner, ty: TypeId) -> bool {
        let Type::Nominal { class, args } = interner.get(ty) else {
            return false;
        };
        matches!(self.index.class_name_for_id(*class), Some("Array" | "Hash"))
            && !args.is_empty()
            && args.iter().all(|&a| !self.gradual_parameter(interner, a))
    }

    /// `MutationRejoin.partially_gradual_hash?` (`mutation_rejoin.rb:148`).
    fn partially_gradual_hash(&self, interner: &Interner, ty: TypeId) -> bool {
        let Type::Nominal { class, args } = interner.get(ty) else {
            return false;
        };
        self.index.class_name_for_id(*class) == Some("Hash")
            && args.len() == 2
            && args.iter().any(|&a| self.gradual_parameter(interner, a))
            && args.iter().any(|&a| !self.gradual_parameter(interner, a))
    }

    /// `MutationRejoin.precise_array?` (`mutation_rejoin.rb:307`).
    fn precise_array(&self, interner: &Interner, ty: TypeId) -> bool {
        let Type::Nominal { class, args } = interner.get(ty) else {
            return false;
        };
        self.index.class_name_for_id(*class) == Some("Array")
            && args.len() == 1
            && !self.gradual_parameter(interner, args[0])
    }

    /// `MutationRejoin.widen_synthesised` (`mutation_rejoin.rb:175`).
    fn widen_synthesised(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        class_name: &str,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> Option<TypeId> {
        let pre_state = self.value_pin_widened_args(interner, ty);
        let rewritten = self.rewrite_arm(interner, pre_state, method);
        let rejoined = match class_name {
            "Array" if crate::ARRAY_MUTATORS.contains(&method) => {
                self.synthesised_array_join(interner, rewritten, method, arg_types)
            }
            "Hash" if crate::HASH_MUTATORS.contains(&method) => {
                self.synthesised_hash_join(interner, rewritten, method, arg_types)
            }
            _ => return None,
        };
        (rejoined != ty).then_some(rejoined)
    }

    /// `MutationRejoin.synthesised_array_join` (`mutation_rejoin.rb:258`).
    fn synthesised_array_join(
        &self,
        interner: &mut Interner,
        carrier: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> TypeId {
        if !ARRAY_CONTENT_ADDERS.contains(&method) || arg_types.is_empty() {
            return carrier;
        }
        let stored = self.array_added_elements(interner, method, arg_types);
        let added = self.value_pin_widened_list(interner, &stored);
        let added = if added.is_empty() {
            vec![self.content_untyped(interner)]
        } else {
            added
        };
        self.join_array_content(interner, carrier, &added)
    }

    /// `MutationRejoin.synthesised_hash_join` (`mutation_rejoin.rb:265`).
    fn synthesised_hash_join(
        &self,
        interner: &mut Interner,
        carrier: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> TypeId {
        if !HASH_CONTENT_ADDERS.contains(&method) || arg_types.is_empty() {
            return carrier;
        }
        let key = arg_types[0].unwrap_or_else(|| self.content_untyped(interner));
        let value = arg_types[arg_types.len() - 1].unwrap_or_else(|| self.content_untyped(interner));
        let pair = self.value_pin_widened_list(interner, &[key, value]);
        if pair.len() != 2 {
            return carrier;
        }
        self.join_hash_content(interner, carrier, &[(pair[0], pair[1])])
    }

    /// `MutationRejoin.widen_precise_array` (`mutation_rejoin.rb:307`).
    fn widen_precise_array(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> Option<TypeId> {
        if matches!(method, "map!" | "collect!" | "flatten!") {
            let rewritten = self.rewrite_arm(interner, ty, method);
            return (rewritten != ty).then_some(rewritten);
        }
        if !ARRAY_CONTENT_ADDERS.contains(&method) || arg_types.is_empty() {
            return None;
        }
        let Type::Nominal { args, .. } = interner.get(ty) else {
            return None;
        };
        let element = args[0];
        let stored = self.array_added_elements(interner, method, arg_types);
        if self.already_held(interner, element, &stored) {
            return None;
        }
        let added = self.value_pin_widened_list(interner, &stored);
        let admitted = self.precise_admitted(interner, element, &added);
        let pre_state = self.value_pin_widened_args(interner, ty);
        let floored = self.gradual_floor(interner, admitted);
        let rejoined = self.join_array_content(interner, pre_state, &floored);
        (rejoined != ty).then_some(rejoined)
    }

    /// `MutationRejoin.already_held?` without the gradual `Acceptance`
    /// lattice: structural membership only. Conservative — a store that
    /// `Acceptance` would treat as already held still re-joins, which floors
    /// rather than inventing a member.
    fn already_held(&self, interner: &Interner, element: TypeId, stored: &[TypeId]) -> bool {
        if stored.is_empty() {
            return false;
        }
        let held = Self::content_members(interner, element);
        stored.iter().all(|&ty| {
            if Self::carries_dynamic(interner, ty) {
                return false;
            }
            Self::content_members(interner, ty)
                .iter()
                .all(|m| held.contains(m))
        })
    }

    fn carries_dynamic(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Dynamic(_) => true,
            Type::Union(members) | Type::Intersection(members) => {
                members.iter().any(|&m| Self::carries_dynamic(interner, m))
            }
            Type::Nominal { args, .. } => {
                args.iter().any(|&a| Self::carries_dynamic(interner, a))
            }
            Type::Tuple(elems) => elems.iter().any(|&e| Self::carries_dynamic(interner, e)),
            Type::HashShape(members, _) => members
                .iter()
                .any(|m| Self::carries_dynamic(interner, m.value)),
            Type::Difference { base, .. } | Type::Refined { base, .. } => {
                Self::carries_dynamic(interner, *base)
            }
            _ => false,
        }
    }

    /// `MutationRejoin.precise_admitted` (`mutation_rejoin.rb:328`) without
    /// `Acceptance`: a member the precise element already lists joins as
    /// itself; any other takes the `Dynamic[top]` floor.
    fn precise_admitted(
        &self,
        interner: &mut Interner,
        element: TypeId,
        added: &[TypeId],
    ) -> Vec<TypeId> {
        let held = Self::content_members(interner, element);
        let u = self.content_untyped(interner);
        added
            .iter()
            .flat_map(|&ty| {
                Self::content_members(interner, ty)
                    .into_iter()
                    .map(|m| if held.contains(&m) { m } else { u })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// `MutationRejoin.value_pin_widened_args` (`mutation_rejoin.rb:357`):
    /// the nominal with every type argument `widen_value_pinned` — the
    /// re-opened-carrier half of `widen_tuple`'s `values: :widen`.
    fn value_pin_widened_args(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        let Type::Nominal { class, args } = interner.get(ty) else {
            return ty;
        };
        let class = *class;
        let args = args.clone();
        let new_args: Vec<TypeId> = args
            .iter()
            .map(|&a| self.widen_value_pinned(a, interner))
            .collect();
        interner.intern(Type::Nominal {
            class,
            args: new_args,
        })
    }

    /// `HashLookupMutation.widen_shape` (`hash_lookup_mutation.rb:35`):
    /// `default=` / `default_proc=` open a closed shape in place — the known
    /// pairs and their values survive, but unlisted keys are unknown rather
    /// than absent. `compare_by_identity` leaves an identity-stable key set
    /// closed; any other key set widens as a storing mutator does, with a
    /// `Dynamic[top]` arm on the value side (a read may hit or miss, and a
    /// default may apply).
    pub(crate) fn widen_hash_lookup_shape(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        method: &str,
    ) -> Option<TypeId> {
        let Type::HashShape(members, open) = interner.get(ty) else {
            return None;
        };
        match method {
            "default=" | "default_proc=" => {
                if *open {
                    None
                } else {
                    Some(interner.intern(Type::HashShape(members.clone(), true)))
                }
            }
            "compare_by_identity" => {
                let sensitive = members.iter().any(|m| Self::identity_sensitive_key(&m.key));
                if !sensitive {
                    return None;
                }
                let args = self.widen_hash_shape_args(interner, &members.clone(), *open, false);
                let (key, value) = (args[0], args[1]);
                let u = self.content_untyped(interner);
                let value = self.content_union(interner, &[value, u]);
                self.nominal_args(interner, "Hash", vec![key, value])
            }
            _ => None,
        }
    }

    /// `HashLookupMutation.identity_stable_key?` inverted: Symbols, the
    /// `true` / `false` / `nil` singletons and CRuby fixnums keep hitting
    /// the stored pair under `compare_by_identity`; Strings, heap Floats,
    /// bignums and unknown keys may not.
    fn identity_sensitive_key(key: &ShapeKey) -> bool {
        match key {
            ShapeKey::Sym(_) | ShapeKey::Bool(_) | ShapeKey::Nil => false,
            ShapeKey::Int(v) => !((-(1_i64 << 62))..=((1_i64 << 62) - 1)).contains(v),
            ShapeKey::Str(_)
            | ShapeKey::BrokenStr(_)
            | ShapeKey::BigInt(_)
            | ShapeKey::Float(_)
            | ShapeKey::Other => true,
        }
    }

    /// `MutationWidening.widen_tuple` / `widen_hash_shape` at their default
    /// `values: :widen` mode, independent of a particular mutator. This is
    /// the shape-erasure operation `for_collection_after` applies when a
    /// loop body may have changed the collection it iterated.
    pub(crate) fn shape_erased_nominal(
        &self,
        interner: &mut Interner,
        ty: TypeId,
    ) -> Option<TypeId> {
        match interner.get(ty) {
            Type::Tuple(elems) => {
                let elems = elems.clone();
                let args = self.widen_tuple_args(interner, &elems, false);
                self.nominal_args(interner, "Array", args)
            }
            Type::HashShape(members, open) => {
                let members = members.clone();
                let args = self.widen_hash_shape_args(interner, &members, *open, false);
                self.nominal_args(interner, "Hash", args)
            }
            _ => None,
        }
    }

    /// The nominal a literal carrier widens to under `method` — the port of
    /// the `Tuple` / `HashShape` arms of `widen_carrier`, content args
    /// included. `keep` is the resolved `values:` mode (`:keep` under
    /// `RewriteMutation.values_mode`).
    pub(crate) fn widened_shape_nominal(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        method: &str,
    ) -> Option<TypeId> {
        match interner.get(ty) {
            Type::Tuple(elems) if crate::ARRAY_MUTATORS.contains(&method) => {
                let elems = elems.clone();
                let keep = !VALUE_REWRITING_MUTATORS.contains(&method)
                    || rewrite_keeps_values("Array", method);
                let args = self.widen_tuple_args(interner, &elems, keep);
                self.nominal_args(interner, "Array", args)
            }
            Type::HashShape(members, open) if crate::HASH_MUTATORS.contains(&method) => {
                let members = members.clone();
                let keep = !VALUE_REWRITING_MUTATORS.contains(&method)
                    || rewrite_keeps_values("Hash", method);
                let args = self.widen_hash_shape_args(interner, &members, *open, keep);
                self.nominal_args(interner, "Hash", args)
            }
            _ => None,
        }
    }

    /// The seed-and-store join for a literal carrier — the
    /// `join_added_elements` / `join_added_pairs` call `widen_carrier`
    /// wraps the widened mint in.
    /// S11c (#1151): whether a binding carries CONTENT evidence — a
    /// literal shape (`Tuple` / `HashShape`), a nominal with type
    /// arguments, or a union holding such an arm. The splices serve a
    /// mutated local's evaluator binding only under this predicate: a
    /// BARE nominal (no arguments) can be the port's call-typed mint of a
    /// seed the reference declines entirely (the `Kernel#Array(<untyped>)`
    /// overload family — the port pins an overload where the reference
    /// cannot discriminate, rigor-rs elem_test), and serving it at a
    /// `def`-body site unmasks that pre-existing typing divergence as a
    /// fresh undefined-method (`dev_info_client.rb`'s `.presence` in the
    /// standing set). Content-joined bindings are the reference-faithful
    /// answers this slice exists to serve; anything else stays with the
    /// legacy env exactly as on master.
    pub(crate) fn content_evidenced(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Nominal { args, .. } => !args.is_empty(),
            Type::Union(members) => members.iter().any(|&m| Self::content_evidenced(interner, m)),
            _ => false,
        }
    }

    pub(crate) fn join_mutation_content(
        &self,
        interner: &mut Interner,
        pre_ty: TypeId,
        widened: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> TypeId {
        match interner.get(pre_ty) {
            Type::Tuple(elems) => {
                let elems = elems.clone();
                self.join_added_elements(interner, widened, method, arg_types, &elems)
            }
            Type::HashShape(_, _) => {
                let (sk, sv) = self.hash_shape_key_values(interner, pre_ty);
                self.join_added_pairs(interner, widened, method, arg_types, &sk, &sv)
            }
            _ => widened,
        }
    }

    /// `UnknownStoreWidening.gradual_content`
    /// (`unknown_store_widening.rb:283`): every type argument of an
    /// `Array`/`Hash` nominal joined with `Dynamic[top]`, member-wise
    /// through a `Union` and a `Difference`'s base — the alias floor's
    /// unknown-store finish.
    pub(crate) fn gradual_content(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        match interner.get(ty) {
            Type::Union(members) => {
                let mapped: Vec<TypeId> = members
                    .clone()
                    .iter()
                    .map(|&m| self.gradual_content(interner, m))
                    .collect();
                self.content_union(interner, &mapped)
            }
            Type::Difference { base, removed } => {
                let (base, removed) = (*base, *removed);
                let b = self.gradual_content(interner, base);
                interner.intern(Type::Difference {
                    base: b,
                    removed,
                })
            }
            Type::Nominal { class, args }
                if matches!(
                    self.index.class_name_for_id(*class),
                    Some("Array" | "Hash")
                ) && !args.is_empty() =>
            {
                let class = *class;
                let args = args.clone();
                let u = self.content_untyped(interner);
                let new_args: Vec<TypeId> = args
                    .iter()
                    .map(|&a| self.content_union(interner, &[a, u]))
                    .collect();
                interner.intern(Type::Nominal {
                    class,
                    args: new_args,
                })
            }
            _ => ty,
        }
    }

    /// `UnknownStoreWidening.literal_carrier?`
    /// (`unknown_store_widening.rb:236`): a carrier that still records its
    /// slots or keys — a `Tuple`/`HashShape`, alone or in a `Union`.
    pub(crate) fn literal_carrier(interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Union(members) => members.iter().any(|&m| Self::literal_carrier(interner, m)),
            _ => false,
        }
    }

    // ----------------------------------------------------------------
    // ADR-135 WD6 — the mutable-value floor (upstream #3653 state)
    // ----------------------------------------------------------------

    /// `UnknownStoreWidening.mutable_value_floor` at #3653: the mutable-value
    /// floor. Member-wise on a `Union`, the identity on a type that carries no
    /// content fact, idempotent, and wider than its input. Every carrier takes
    /// `callee_block_floor` except a closed non-empty `HashShape`, which keeps
    /// its keys, stays closed, and keeps each key's presence while every value
    /// goes `Dynamic[top]`. A literal String therefore reads the nominal
    /// `String` (no Dynamic wrapper), as it does under the callee floor.
    pub(crate) fn mutable_value_floor(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        match interner.get(ty) {
            Type::Union(members) => {
                let members = members.clone();
                self.union_floor(interner, &members)
            }
            Type::HashShape(members, open) if !*open && !members.is_empty() => {
                let members = members.clone();
                self.gradual_values(interner, ty, &members)
            }
            // A broken-UTF-8 String literal is a content carrier (`literal_shape?`)
            // but its `upcase`/`downcase`/`capitalize`/`swapcase` fold is
            // `Unrepresentable` (untyped) on v0.4.9 (`folding.rs`), so keeping
            // a `Dynamic[String]` facet here would let the RBS `String` return
            // witness a chained typo v0.4.9 never emits. Floor it fully gradual
            // (`Dynamic[top]`) so the pin stays a strict zero-FP subset.
            Type::Constant(Scalar::BrokenStr(_)) => interner.untyped(),
            _ => self.mutable_gradual_floor(interner, ty),
        }
    }

    /// `UnknownStoreWidening.union_floor` (v0.5.1 / 31c68195b): floor each
    /// member, dropping a gradual floor of a literal whose class nominal the
    /// union already holds (`String | "a"` reads `String`).
    fn union_floor(&self, interner: &mut Interner, members: &[TypeId]) -> TypeId {
        let floored: Vec<TypeId> = members
            .iter()
            .map(|&m| self.mutable_value_floor(interner, m))
            .collect();
        let kept: Vec<TypeId> = floored
            .into_iter()
            .filter(|&floor| {
                let Type::Dynamic(facet) = interner.get(floor) else {
                    return true;
                };
                let facet = *facet;
                !members.contains(&floor) && !members.contains(&facet)
            })
            .collect();
        self.content_union(interner, &kept)
    }

    /// `UnknownStoreWidening.gradual_floor`: the callee-block floor wrapped
    /// gradual at the top when it changed the carrier (`Constant["a"]` ->
    /// `Dynamic[String]`, a tuple -> `Dynamic[Array[Dynamic[Integer]]]`). An
    /// unchanged type is returned as it is.
    fn mutable_gradual_floor(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        let floored = self.callee_block_floor(interner, ty);
        if floored == ty || matches!(interner.get(floored), Type::Dynamic(_)) {
            return floored;
        }
        self.dynamic_of(interner, floored)
    }

    /// The closed shape `shape` with every value gradual and each key's
    /// presence as it was.
    fn gradual_values(
        &self,
        interner: &mut Interner,
        shape_ty: TypeId,
        members: &[ShapeMember],
    ) -> TypeId {
        if members
            .iter()
            .all(|m| self.gradual_top(interner, m.value))
        {
            return shape_ty;
        }
        let u = interner.untyped();
        let floored: Vec<ShapeMember> = members
            .iter()
            .map(|m| ShapeMember {
                key: m.key.clone(),
                value: u,
                optional: m.optional,
            })
            .collect();
        interner.intern(Type::HashShape(floored, false))
    }

    /// `UnknownStoreWidening.callee_block_floor` at #3653: one unknown store
    /// through `[]=`, the Set-only adder floor, the value-pinned gradual arm,
    /// then `dynamic_elements`.
    fn callee_block_floor(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        let u = interner.untyped();
        let widened = self
            .widen_store(interner, ty, "[]=", &[Some(u), Some(u)])
            .unwrap_or(ty);
        let widened = self.callee_set_floor(interner, widened).unwrap_or(widened);
        let widened = if self.value_pinned_collection(interner, widened) {
            self.gradual_content(interner, widened)
        } else {
            widened
        };
        self.dynamic_elements(interner, widened)
    }

    /// `UnknownStoreWidening.widen_store` at #3653: `widen_for_mutator`
    /// followed by the gradual arm on every site that can store.
    fn widen_store(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        method: &str,
        arg_types: &[Option<TypeId>],
    ) -> Option<TypeId> {
        let widened = self.widen_mutated_binding(ty, method, arg_types, interner)?;
        if VALUE_PRESERVING_MUTATORS.contains(&method) && !Self::literal_carrier(interner, ty) {
            Some(widened)
        } else {
            Some(self.gradual_content(interner, widened))
        }
    }

    /// `UnknownStoreWidening.callee_set_floor` at #3653: a Set-only adder
    /// (`add`) takes one unknown store. The port has no Constant[Set] carrier
    /// and no Set mutator widening, so this declines (None) as the reference
    /// does for every non-Set type.
    fn callee_set_floor(&self, interner: &mut Interner, ty: TypeId) -> Option<TypeId> {
        let u = interner.untyped();
        let widened = self.widen_store(interner, ty, "add", &[Some(u)])?;
        Some(self.dynamic_elements(interner, widened))
    }

    /// `UnknownStoreWidening.value_pinned_collection?`: an `Array` / `Hash`
    /// nominal with a value-pinned type argument.
    fn value_pinned_collection(&self, interner: &mut Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Union(members) => {
                let members = members.clone();
                members
                    .iter()
                    .any(|&m| self.value_pinned_collection(interner, m))
            }
            Type::Difference { base, .. } => {
                let base = *base;
                self.value_pinned_collection(interner, base)
            }
            Type::Nominal { class, args } => {
                let is_collection = matches!(
                    self.index.class_name_for_id(*class),
                    Some("Array" | "Hash")
                );
                if !is_collection {
                    return false;
                }
                let args = args.clone();
                args.iter()
                    .any(|&arg| self.widen_value_pinned(arg, interner) != arg)
            }
            _ => false,
        }
    }

    /// `UnknownStoreWidening.dynamic_elements`: each container element with a
    /// `Dynamic[top]` member and a class member becomes `Dynamic[class]`.
    fn dynamic_elements(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        match interner.get(ty) {
            Type::Union(members) => {
                let members = members.clone();
                let mapped: Vec<TypeId> = members
                    .iter()
                    .map(|&m| self.dynamic_elements(interner, m))
                    .collect();
                self.content_union(interner, &mapped)
            }
            Type::Difference { base, removed } => {
                let (base, removed) = (*base, *removed);
                let base = self.dynamic_elements(interner, base);
                Algebra::difference(interner, base, removed)
            }
            Type::Nominal { class, args } => {
                let class = *class;
                let is_container = matches!(
                    self.index.class_name_for_id(class),
                    Some("Array" | "Hash" | "Set")
                );
                if !is_container || args.is_empty() {
                    return ty;
                }
                let args = args.clone();
                let new_args: Vec<TypeId> = args
                    .iter()
                    .map(|&arg| self.dynamic_element(interner, arg))
                    .collect();
                interner.intern(Type::Nominal {
                    class,
                    args: new_args,
                })
            }
            _ => ty,
        }
    }

    /// `UnknownStoreWidening.gradual_top?`: `Dynamic[top]` (port has no
    /// interface facet).
    fn gradual_top(&self, interner: &Interner, ty: TypeId) -> bool {
        matches!(interner.get(ty), Type::Dynamic(facet) if *facet == interner.top())
    }

    /// `DynamicOrigin.dynamic` — wraps a static facet, collapsing `Top` (and
    /// nested `Dynamic`) to `untyped`.
    fn dynamic_of(&self, interner: &mut Interner, facet: TypeId) -> TypeId {
        let unwrapped = match interner.get(facet) {
            Type::Dynamic(inner) => *inner,
            _ => facet,
        };
        if unwrapped == interner.top() {
            interner.untyped()
        } else {
            interner.intern(Type::Dynamic(unwrapped))
        }
    }

    /// `UnknownStoreWidening.dynamic_element`: `Dynamic[top] | A | B` becomes
    /// `Dynamic[A | B]` for the class members; a literal member stays.
    fn dynamic_element(&self, interner: &mut Interner, arg: TypeId) -> TypeId {
        let members: Vec<TypeId> = match interner.get(arg) {
            Type::Union(members) => members.clone(),
            _ => vec![arg],
        };
        let mut gradual: Vec<TypeId> = Vec::new();
        let mut known: Vec<TypeId> = Vec::new();
        for &m in &members {
            if self.gradual_top(interner, m) {
                gradual.push(m);
            } else {
                known.push(m);
            }
        }
        if gradual.is_empty() {
            return arg;
        }
        let mut literals: Vec<TypeId> = Vec::new();
        let mut classes: Vec<TypeId> = Vec::new();
        for &m in &known {
            if matches!(interner.get(m), Type::Constant(_)) {
                literals.push(m);
            } else {
                classes.push(m);
            }
        }
        if classes.is_empty() {
            return arg;
        }
        let class_union = self.content_union(interner, &classes);
        let dynamic = self.dynamic_of(interner, class_union);
        let mut out = literals;
        out.push(dynamic);
        self.content_union(interner, &out)
    }

    /// `AliasMutationFloor.literal_shape?` (`alias_mutation_floor.rb:218`):
    /// a literal shape a store can make stale — a `Tuple`, a `HashShape`, a
    /// literal String (or Set, absent in this port), an empty-witness
    /// refinement, alone or in a union.
    pub(crate) fn literal_shape(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Tuple(_) | Type::HashShape(_, _) => true,
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => true,
            Type::Difference { base, removed } => {
                self.removes_empty_witness(interner, *base, *removed)
            }
            Type::Union(members) => members
                .iter()
                .any(|&m| self.literal_shape(interner, m)),
            _ => false,
        }
    }

    /// `Difference#removes_empty_witness?`: `removed` is the empty witness of
    /// a `Nominal` base (`""` for String, `0` for Integer, `Tuple[]` for
    /// Array, `HashShape{}` for Hash).
    fn removes_empty_witness(
        &self,
        interner: &Interner,
        base: TypeId,
        removed: TypeId,
    ) -> bool {
        let Type::Nominal { class, .. } = interner.get(base) else {
            return false;
        };
        let Some(name) = self.index.class_name_for_id(*class) else {
            return false;
        };
        match name {
            "String" => {
                matches!(interner.get(removed), Type::Constant(Scalar::Str(s)) if s.is_empty())
            }
            "Integer" => matches!(interner.get(removed), Type::Constant(Scalar::Int(0))),
            "Array" => matches!(interner.get(removed), Type::Tuple(elems) if elems.is_empty()),
            "Hash" => {
                matches!(interner.get(removed), Type::HashShape(members, false) if members.is_empty())
            }
            _ => false,
        }
    }

    // ----------------------------------------------------------------
    // Upstream #3264 — `MutatedCarrierWidening` / `MutatedElementCensus`
    // applied to a typed constant table entry.
    // ----------------------------------------------------------------

    /// `MutatedCarrierWidening.widen_mutated_constants`: whole-name mutations
    /// floor the carrier first (`census_mutated_type`), then each element path
    /// widens only the element it reaches (`MutatedElementCensus.widen`),
    /// shallowest path first. The mutation info's paths are already ordered by
    /// the file census.
    pub(crate) fn apply_const_mutation(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        mutation: &crate::source_index::ConstMutationInfo,
    ) -> TypeId {
        if mutation.is_empty() {
            return ty;
        }
        let mut current = ty;
        if mutation.whole {
            current = self.census_mutated_type(interner, current);
        }
        for steps in &mutation.elements {
            if let Some(updated) = self.census_widen(interner, current, steps) {
                current = updated;
            }
        }
        current
    }

    /// `Type::Combinator.dynamic` (idempotent on an existing `Dynamic` facet,
    /// `Dynamic[top]` for `Top`).
    fn dynamic_facet(&self, interner: &mut Interner, facet: TypeId) -> TypeId {
        match interner.get(facet) {
            Type::Top => interner.untyped(),
            Type::Dynamic(_) => facet,
            _ => interner.intern(Type::Dynamic(facet)),
        }
    }

    /// `MutatedCarrierWidening.census_mutated_type`: each member carrier stops
    /// claiming its contents are complete, then the union is wrapped in
    /// `Dynamic`.
    fn census_mutated_type(&self, interner: &mut Interner, ty: TypeId) -> TypeId {
        let base = match interner.get(ty) {
            Type::Dynamic(facet) => *facet,
            _ => ty,
        };
        let members: Vec<TypeId> = match interner.get(base) {
            Type::Union(members) => members.clone(),
            _ => vec![base],
        };
        let mapped: Vec<TypeId> = members
            .iter()
            .map(|&member| self.census_unpinned_carrier(interner, member))
            .collect();
        let union = Algebra::union(interner, &mapped);
        self.dynamic_facet(interner, union)
    }

    /// `MutatedCarrierWidening.census_unpinned_carrier`.
    fn census_unpinned_carrier(&self, interner: &mut Interner, member: TypeId) -> TypeId {
        let ty = interner.get(member).clone();
        match ty {
            Type::HashShape(_, _) => {
                let u = inner_untyped(interner);
                self.nominal_args(interner, "Hash", vec![u, u]).unwrap_or(u)
            }
            Type::Tuple(_) => {
                let u = inner_untyped(interner);
                self.nominal_args(interner, "Array", vec![u]).unwrap_or(u)
            }
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => {
                self.nominal_or_untyped("String", interner)
            }
            Type::Nominal { .. } => {
                let pinned = self.census_value_pinned_collection(interner, member);
                let unpinned = self.census_unpinned_content(interner, member);
                if pinned {
                    self.gradual_content(interner, unpinned)
                } else {
                    unpinned
                }
            }
            Type::Difference { base, .. } => self.census_unpinned_carrier(interner, base),
            Type::Refined { base, .. } => self.census_unpinned_carrier(interner, base),
            _ => member,
        }
    }

    /// `UnknownStoreWidening.value_pinned_collection?`.
    fn census_value_pinned_collection(&self, interner: &mut Interner, ty: TypeId) -> bool {
        let current = interner.get(ty).clone();
        match current {
            Type::Union(members) => members
                .iter()
                .any(|&member| self.census_value_pinned_collection(interner, member)),
            Type::Difference { base, .. } => {
                self.census_value_pinned_collection(interner, base)
            }
            Type::Nominal { class, args } => {
                matches!(self.index.class_name_for_id(class), Some("Array" | "Hash"))
                    && args
                        .iter()
                        .any(|&arg| self.widen_value_pinned(arg, interner) != arg)
            }
            _ => false,
        }
    }

    /// `MutatedCarrierWidening.census_unpinned_content`.
    fn census_unpinned_content(&self, interner: &mut Interner, nominal: TypeId) -> TypeId {
        let Type::Nominal { class, args } = interner.get(nominal).clone() else {
            return nominal;
        };
        if !matches!(self.index.class_name_for_id(class), Some("Array" | "Hash"))
            || args.is_empty()
        {
            return nominal;
        }
        let mapped: Vec<TypeId> = args
            .iter()
            .map(|&arg| self.census_unpinned_argument(interner, arg))
            .collect();
        if mapped == args {
            nominal
        } else {
            interner.intern(Type::Nominal {
                class,
                args: mapped,
            })
        }
    }

    /// `MutatedCarrierWidening.census_unpinned_argument`.
    fn census_unpinned_argument(&self, interner: &mut Interner, arg: TypeId) -> TypeId {
        let current = interner.get(arg).clone();
        match current {
            Type::Tuple(_) | Type::HashShape(_, _) => {
                self.census_unpinned_carrier(interner, arg)
            }
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_)) => {
                self.nominal_or_untyped("String", interner)
            }
            Type::Nominal { .. } => self.census_unpinned_content(interner, arg),
            Type::Union(members) => {
                let mapped: Vec<TypeId> = members
                    .iter()
                    .map(|&member| self.census_unpinned_argument(interner, member))
                    .collect();
                if mapped == members {
                    arg
                } else {
                    Algebra::union(interner, &mapped)
                }
            }
            _ => arg,
        }
    }

    /// `MutatedElementCensus.mutable?`.
    fn census_mutable(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Constant(s) => matches!(s, Scalar::Str(_) | Scalar::BrokenStr(_)),
            Type::Tuple(_)
            | Type::HashShape(_, _)
            | Type::Dynamic(_)
            | Type::Difference { .. }
            | Type::Refined { .. } => true,
            Type::Nominal { class, .. } => {
                !CENSUS_IMMUTABLE_CLASSES
                    .contains(&self.index.class_name_for_id(*class).unwrap_or(""))
            }
            Type::Union(members) | Type::Intersection(members) => {
                members.iter().any(|&member| self.census_mutable(interner, member))
            }
            _ => false,
        }
    }

    /// `MutatedElementCensus.leaf`.
    fn census_leaf(&self, interner: &mut Interner, ty: TypeId) -> Option<TypeId> {
        if !self.census_mutable(interner, ty) {
            return None;
        }
        let after = self.census_mutated_type(interner, ty);
        (after != ty).then_some(after)
    }

    /// `MutatedElementCensus.widen`.
    fn census_widen(
        &self,
        interner: &mut Interner,
        ty: TypeId,
        steps: &[ConstElementStep],
    ) -> Option<TypeId> {
        if steps.is_empty() {
            return self.census_leaf(interner, ty);
        }
        let current = interner.get(ty).clone();
        let rest = &steps[1..];
        match current {
            Type::Tuple(elems) => {
                let mut out = elems.clone();
                let mut widened_any = false;
                for position in census_tuple_positions(elems.len(), &steps[0]) {
                    if let Some(inner) = self.census_widen(interner, elems[position], rest) {
                        out[position] = inner;
                        widened_any = true;
                    }
                }
                widened_any.then(|| interner.intern(Type::Tuple(out)))
            }
            Type::HashShape(members, open) => {
                let targets = census_hash_targets(&members, steps);
                let mut out = members.clone();
                let mut widened_any = false;
                for (key, remaining) in targets {
                    if let Some(index) =
                        out.iter().position(|member| member.key == key)
                    {
                        if let Some(inner) =
                            self.census_widen(interner, out[index].value, &remaining)
                        {
                            out[index].value = inner;
                            widened_any = true;
                        }
                    }
                }
                widened_any.then(|| interner.intern(Type::HashShape(out, open)))
            }
            Type::Union(members) => {
                let mut widened_any = false;
                let rebuilt: Vec<TypeId> = members
                    .iter()
                    .map(|&member| match self.census_widen(interner, member, steps) {
                        Some(widened) => {
                            widened_any = true;
                            widened
                        }
                        None => member,
                    })
                    .collect();
                widened_any.then(|| Algebra::union(interner, &rebuilt))
            }
            Type::Dynamic(facet) => self
                .census_widen(interner, facet, steps)
                .map(|inner| self.dynamic_facet(interner, inner)),
            Type::Difference { base, removed } => self
                .census_widen(interner, base, steps)
                .map(|inner| Algebra::difference(interner, inner, removed)),
            Type::Nominal { .. } => {
                let updated = self.census_unpinned_content(interner, ty);
                (updated != ty).then_some(updated)
            }
            _ => None,
        }
    }
}

/// `MutatedElementCensus::IMMUTABLE_CLASSES`.
const CENSUS_IMMUTABLE_CLASSES: &[&str] = &[
    "Integer",
    "Float",
    "Rational",
    "Complex",
    "Symbol",
    "TrueClass",
    "FalseClass",
    "NilClass",
    "Range",
];

fn inner_untyped(interner: &mut Interner) -> TypeId {
    interner.untyped()
}

fn census_tuple_positions(size: usize, step: &ConstElementStep) -> Vec<usize> {
    match step {
        ConstElementStep::All
        | ConstElementStep::Sym(_)
        | ConstElementStep::Str(_)
        | ConstElementStep::BrokenStr(_) => (0..size).collect(),
        ConstElementStep::First => {
            if size == 0 {
                Vec::new()
            } else {
                vec![0]
            }
        }
        ConstElementStep::Last => {
            if size == 0 {
                Vec::new()
            } else {
                vec![size - 1]
            }
        }
        ConstElementStep::Index(index) => {
            let position = if *index < 0 { *index + size as i64 } else { *index };
            if position >= 0 && (position as usize) < size {
                vec![position as usize]
            } else {
                Vec::new()
            }
        }
        ConstElementStep::BigInt(_) => Vec::new(),
    }
}

fn census_hash_target(
    key: ShapeKey,
    members: &[ShapeMember],
    rest: &[ConstElementStep],
) -> Vec<(ShapeKey, Vec<ConstElementStep>)> {
    if members.iter().any(|member| member.key == key) {
        vec![(key, rest.to_vec())]
    } else {
        Vec::new()
    }
}

fn census_hash_targets(
    members: &[ShapeMember],
    steps: &[ConstElementStep],
) -> Vec<(ShapeKey, Vec<ConstElementStep>)> {
    let rest = &steps[1..];
    match &steps[0] {
        ConstElementStep::All => members
            .iter()
            .map(|member| (member.key.clone(), rest.to_vec()))
            .collect(),
        ConstElementStep::Sym(sym) => {
            census_hash_target(ShapeKey::Sym(sym.clone()), members, rest)
        }
        ConstElementStep::Str(s) => {
            census_hash_target(ShapeKey::Str(s.clone()), members, rest)
        }
        ConstElementStep::BrokenStr(bytes) => {
            census_hash_target(ShapeKey::BrokenStr(bytes.clone()), members, rest)
        }
        ConstElementStep::Index(index) => {
            census_hash_target(ShapeKey::Int(*index), members, rest)
        }
        ConstElementStep::BigInt(digits) => {
            census_hash_target(ShapeKey::BigInt(digits.clone()), members, rest)
        }
        ConstElementStep::First => {
            let reaches_value = matches!(
                rest.first(),
                Some(
                    ConstElementStep::Index(1)
                        | ConstElementStep::Index(-1)
                        | ConstElementStep::Last
                        | ConstElementStep::All
                )
            );
            if !reaches_value {
                return Vec::new();
            }
            let remaining = rest[1..].to_vec();
            members
                .iter()
                .map(|member| (member.key.clone(), remaining.clone()))
                .collect()
        }
        ConstElementStep::Last => Vec::new(),
    }
}
