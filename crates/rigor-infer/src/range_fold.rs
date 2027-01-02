//! ADR-109 stage 1 (rigor-rs#130): calls whose one argument is a Range
//! LITERAL, read through the literal's endpoints.
//!
//! A static range literal types `Constant<Range>` (the reference's
//! `Constant[1..6]`), and these are the reference's precise folds that read
//! such a literal's endpoints, answered at their CLASS:
//!
//! * `RandomFolding.interval_for_args` (`random_folding.rb`) — `rand(1..6)`
//!   and `Random.rand(1.0..2.0)` land in the range, a bounded carrier of the
//!   range's own class (`Integer[1..6]`, `Float[1.0..2.0]`). The port answers
//!   the bare class: parity is `(rule, location)` (ADR-0002), and the bounded
//!   spelling is stage 2/3 of the issue.
//! * #861's `try_fold_unbounded_clamp` (`constant_folding.rb`) — `i.clamp(1..9)`
//!   on a bare `Integer` / `Float` receiver.
//!
//! Every shape these folds decline falls back to Dynamic here, never to a
//! guess. The reference's RBS envelope behind a declined `rand` is nilable
//! (`Kernel#rand: (::Range[Integer]) -> Integer?`), so its carrier there is
//! one no negative rule witnesses on.

use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::ty::prev_float;
use rigor_types::{FloatRangeScalar, Interner, Scalar, Type, TypeId};

use crate::{TypeEnv, Typer};

/// One present endpoint of a range literal, as the reference's
/// `static_range_endpoint` reads it — narrowed to the two numeric classes
/// these folds read. A String endpoint (`'a'..'z'`), a Bignum, `nil` written
/// out, or anything the port does not pin to a value declines.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Endpoint {
    Int(i64),
    Float(f64),
}

/// The match whose group facts a `MatchData#[]` read resolves through: the
/// frame's proven `$~` (its `$~()`/`$~[key]` globals) or a local carrying
/// match-call facts.
enum GroupView {
    Frame,
    Local(String),
}

/// A `MatchData#[]` key: a constant Integer (possibly negative) or a
/// constant String/Symbol group name.
enum ReadKey {
    Index(i64),
    Name(String),
}

impl Endpoint {
    fn to_f(self) -> f64 {
        match self {
            Endpoint::Int(i) => i as f64,
            Endpoint::Float(f) => f,
        }
    }
}

/// A range literal whose PRESENT endpoints all pin to an `Integer` / `Float`
/// value. `None` on a side is the literal's missing end (`1..`, `..9`).
#[derive(Clone, Copy, Debug)]
struct LiteralRange {
    lo: Option<Endpoint>,
    hi: Option<Endpoint>,
    exclude_end: bool,
}

impl<'i> Typer<'i> {
    fn range_endpoint(
        &self,
        ast: &LoweredAst,
        id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<Endpoint> {
        let ty = self.type_of(ast, id, env, interner);
        match interner.get(ty) {
            Type::Constant(Scalar::Int(i)) => Some(Endpoint::Int(*i)),
            Type::Constant(Scalar::Float(f)) => Some(Endpoint::Float(*f)),
            _ => None,
        }
    }

    /// `arg` as a range literal with at least one end, every present end a
    /// pinned `Integer` / `Float`; `None` for any other argument.
    fn literal_range(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<LiteralRange> {
        let Node::Range { left, right, exclude_end, .. } = ast.get(arg) else {
            return None;
        };
        let (left, right, exclude_end) = (*left, *right, *exclude_end);
        if left.is_none() && right.is_none() {
            return None;
        }
        let lo = match left {
            Some(l) => Some(self.range_endpoint(ast, l, env, interner)?),
            None => None,
        };
        let hi = match right {
            Some(r) => Some(self.range_endpoint(ast, r, env, interner)?),
            None => None,
        };
        Some(LiteralRange { lo, hi, exclude_end })
    }

    /// `RandomFolding.interval_for_args` for a one-argument draw over the
    /// literal range `arg`: the bounded `Integer[lo..hi]` (`IntegerRange`)
    /// when both ends are Integers (`integer_range_interval`, exclusive end
    /// minus one; `rand(1..1)` stays `Integer[1..1]`, `Combinator.
    /// integer_range` never collapses), and the bounded `Float[lo..hi]`
    /// (`FloatRange`) when either end is a Float (`float_range_interval`,
    /// exclusive end kept; a mixed `1..2.0` reads through `to_f`).
    ///
    /// `None` everywhere else: an open end (`Errno::EDOM`), a non-finite
    /// Float end, an empty range (`rand(5..1)` / `rand(1...1)` return nil,
    /// `Random.rand(5..1)` raises), or a non-numeric endpoint.
    pub(crate) fn random_draw_type(
        &self,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let (lo, hi) = (range.lo?, range.hi?);
        let real = |e: Endpoint| match e {
            Endpoint::Int(_) => true,
            Endpoint::Float(f) => f.is_finite(),
        };
        if !real(lo) || !real(hi) {
            return None;
        }
        match (lo, hi) {
            (Endpoint::Int(lo), Endpoint::Int(hi)) => {
                // `integer_range_interval`: `upper -= 1 if exclusive`.
                let hi = if range.exclude_end { hi.checked_sub(1)? } else { hi };
                (lo <= hi).then(|| {
                    interner.intern(Type::IntegerRange { min: Some(lo), max: Some(hi) })
                })
            }
            _ => {
                let lo = lo.to_f();
                let hi = hi.to_f();
                let max = if range.exclude_end { prev_float(hi) } else { hi };
                if lo > max {
                    return None;
                }
                let r = FloatRangeScalar::new(lo, hi, range.exclude_end)?;
                Some(interner.intern(Type::FloatRange(r)))
            }
        }
    }

    /// `Random#rand` on a `Random.new` instance (`Random.new.rand(1..6)`):
    /// the reference's RBS tier selects one of the three divergent overloads
    /// by the argument's class / literal-Range endpoints (`Integer | Range[
    /// Integer] -> Integer`, `Float | Range[Float] -> Float`, `() -> Float`).
    /// The flat return slot collapses the overload set. A literal Range with
    /// any Integer endpoint takes the Integer overload (declared first);
    /// an all-Float Range takes Float; a numeric argument takes its class's
    /// overload; every other shape declines.
    pub(crate) fn random_instance_rand_type(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let class = match args {
            [] => "Float",
            [only] => {
                let ty = self.type_of(ast, *only, env, interner);
                match interner.get(ty).clone() {
                    Type::Constant(Scalar::Range(range)) => {
                        let mut saw_endpoint = false;
                        let mut has_int = false;
                        let mut has_float = false;
                        for endpoint in [range.begin(), range.end()].into_iter().flatten() {
                            saw_endpoint = true;
                            match endpoint {
                                Scalar::Int(_) | Scalar::BigInt(_) => has_int = true,
                                Scalar::Float(_) => has_float = true,
                                Scalar::Str(_) | Scalar::BrokenStr(_) => {}
                                _ => return None,
                            }
                        }
                        if !saw_endpoint {
                            return None;
                        }
                        if has_int || !has_float {
                            "Integer"
                        } else {
                            "Float"
                        }
                    }
                    Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) => "Integer",
                    Type::Constant(Scalar::Float(_)) => "Float",
                    Type::Nominal { class, args } if args.is_empty() => {
                        match self
                            .index
                            .class_name_for_id(class)
                            .or_else(|| self.source.class_name_for_id(class))
                        {
                            Some("Integer") => "Integer",
                            Some("Float") => "Float",
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(self.nominal_or_untyped(class, interner))
    }

    /// `RegexpFolding.fold_last_match` (regexp_folding.rb:91):
    /// `Regexp.last_match` reads the same match-data slot `$~` tracks, so on
    /// a proven-match edge (the flow engine narrowed `$~` to a non-nil
    /// `MatchData`) the call resolves through it: `MatchData` for the 0-arg
    /// form; for `(N)` a value-pinned positive Integer reads the matching
    /// `$N` global — `String` when the group is unconditional on every
    /// successful match, `nil` when no match ever sets it (inside a negative
    /// lookaround), `String | nil` when it is not; for `(:name)` /
    /// `("name")` the frame's `$~()` count and `$~[key]` slots
    /// (`frame_group_view`, `group_read_type`). `None` — the RBS tier's
    /// `MatchData?` / `String?` — whenever `$~` is not a proven match
    /// (`proven_match?`, regexp_folding.rb:107: only a `Nominal[MatchData]`
    /// proves one; a bare `MatchData?`, `nil` or `Dynamic` does not), so this
    /// never invents a match. Mirrors the global's narrowing exactly, and
    /// rides the same `Scope#forget_match_globals` invalidation because it
    /// reads the same binding. A splat or multi-arg call declines
    /// (`args.size != 1`).
    pub(crate) fn fold_last_match(
        &self,
        ast: &LoweredAst,
        args: &[NodeId],
        args_plain_positional: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        // An unproven `$~` falls to the RBS tier's answer, which the
        // reference's method dispatcher resolves by arity (`() ->
        // MatchData?`, `(int) -> String?`, `(Symbol|String) -> String?`) —
        // every 1-arity overload returns `String?`. The port's
        // all-overloads-agree collapse declines that tier (call_dispatch's
        // divergent-overload rule), so the fold answers the tier's union
        // itself, the same arity reading the legacy nilable source made
        // (fixture 65). A splat or multi-arg call declines (`args.size !=
        // 1`): the arity is unknown.
        let proven = env
            .get("$~")
            .copied()
            .is_some_and(|ty| self.is_nominal_class(interner, ty, "MatchData"));
        if args.is_empty() {
            let match_data = self.nominal_or_untyped("MatchData", interner);
            return if proven {
                Some(match_data)
            } else {
                let nil = interner.nil();
                Some(rigor_types::Algebra::union(interner, &[match_data, nil]))
            };
        }
        if args.len() != 1 || !args_plain_positional {
            return None;
        }
        if proven {
            let arg_ty = self.type_of(ast, args[0], env, interner);
            let key = match interner.get(arg_ty) {
                Type::Constant(Scalar::Int(n)) if *n > 0 => {
                    let n = *n;
                    let string = self.nominal_or_untyped("String", interner);
                    let nil = interner.nil();
                    if let Some(group) = env.get(format!("${n}").as_str()).copied() {
                        if self.is_nominal_class(interner, group, "String") {
                            return Some(string);
                        }
                        if matches!(interner.get(group), Type::Constant(Scalar::Nil)) {
                            return Some(nil);
                        }
                    }
                    return Some(rigor_types::Algebra::union(interner, &[string, nil]));
                }
                Type::Constant(Scalar::Sym(name)) => Some(ReadKey::Name(name.clone())),
                Type::Constant(Scalar::Str(name)) => Some(ReadKey::Name(name.clone())),
                _ => None,
            };
            if let Some(key) = key {
                if let Some(ty) = self.read_group_from_view(
                    GroupView::Frame,
                    key,
                    env,
                    interner,
                ) {
                    return Some(ty);
                }
            }
        }
        let string = self.nominal_or_untyped("String", interner);
        let nil = interner.nil();
        Some(rigor_types::Algebra::union(interner, &[string, nil]))
    }

    /// Whether `ty` is the exact bare `Nominal[class_name]` the reference's
    /// group-slot comparisons read.
    fn is_nominal_class(&self, interner: &Interner, ty: TypeId, class_name: &str) -> bool {
        match interner.get(ty) {
            Type::Nominal { class, args } if args.is_empty() => self
                .index
                .class_name_for_id(*class)
                .or_else(|| self.source.class_name_for_id(*class))
                == Some(class_name),
            _ => false,
        }
    }

    fn is_maybe_string(&self, interner: &Interner, ty: TypeId) -> bool {
        let Type::Union(members) = interner.get(ty) else {
            return false;
        };
        if members.len() != 2 {
            return false;
        }
        let mut string = false;
        let mut nil = false;
        for &member in members {
            if self.is_nominal_class(interner, member, "String") {
                string = true;
            } else if matches!(interner.get(member), Type::Constant(Scalar::Nil)) {
                nil = true;
            }
        }
        string && nil
    }

    /// `RegexpFolding.slot_status` (regexp_folding.rb:150): the status a
    /// `$~[key]` slot's bound type encodes.
    fn slot_status(&self, interner: &Interner, ty: TypeId) -> Option<crate::regex_groups::Status> {
        if self.is_nominal_class(interner, ty, "String") {
            Some(crate::regex_groups::Status::Required)
        } else if self.is_maybe_string(interner, ty) {
            Some(crate::regex_groups::Status::Optional)
        } else if matches!(interner.get(ty), Type::Constant(Scalar::Nil)) {
            Some(crate::regex_groups::Status::Never)
        } else {
            None
        }
    }

    /// `RegexpFolding.frame_group_view` (regexp_folding.rb:143): the group
    /// count the match edge recorded in `$~()`, or `None` when the pattern
    /// was not read.
    fn frame_group_count(&self, env: &TypeEnv, interner: &Interner) -> Option<usize> {
        let count = env.get("$~()").copied()?;
        match interner.get(count) {
            Type::Constant(Scalar::Int(n)) if *n >= 0 => Some(*n as usize),
            _ => None,
        }
    }

    /// The type of `match[key]` on a match whose group count and statuses
    /// `view` reads (`RegexpFolding.group_read_type`, regexp_folding.rb:162):
    /// `String` when required, `nil` when never, `String | nil` when
    /// optional; `None` keeps the RBS answer for an unknown group or a
    /// negative index without a count. Index 0 is the whole match; a
    /// negative index counts back from the last group; an index past the
    /// last group reads nil (`String?`).
    fn read_group_from_view(
        &self,
        view: GroupView,
        key: ReadKey,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let count = match &view {
            GroupView::Frame => self.frame_group_count(env, interner),
            GroupView::Local(name) => crate::match_facts::local_group_count(env, name),
        };
        let resolved = match key {
            ReadKey::Index(mut index) => {
                if index.is_negative() {
                    if let Some(count) = count {
                        index += count as i64 + 1;
                    }
                }
                if index == 0 {
                    return Some(self.nominal_or_untyped("String", interner));
                }
                if index.is_negative() && count.is_none() {
                    return None;
                }
                if index.is_negative() || count.is_some_and(|count| index > count as i64) {
                    let string = self.nominal_or_untyped("String", interner);
                    let nil = interner.nil();
                    return Some(rigor_types::Algebra::union(interner, &[string, nil]));
                }
                crate::regex_groups::GroupKey::Index(index as usize)
            }
            ReadKey::Name(name) => crate::regex_groups::GroupKey::Name(name),
        };
        let status = match &view {
            GroupView::Frame => {
                let slot = match &resolved {
                    crate::regex_groups::GroupKey::Index(index) => format!("$~[{index}]"),
                    crate::regex_groups::GroupKey::Name(name) => format!("$~[{name}]"),
                };
                env.get(slot.as_str())
                    .copied()
                    .and_then(|ty| self.slot_status(interner, ty))
            }
            GroupView::Local(name) => {
                crate::match_facts::local_group_status(env, name, &resolved)
            }
        };
        match status {
            Some(crate::regex_groups::Status::Required) => {
                Some(self.nominal_or_untyped("String", interner))
            }
            Some(crate::regex_groups::Status::Never) => Some(interner.nil()),
            Some(crate::regex_groups::Status::Optional) => {
                let string = self.nominal_or_untyped("String", interner);
                let nil = interner.nil();
                Some(rigor_types::Algebra::union(interner, &[string, nil]))
            }
            None => None,
        }
    }

    /// `MatchDataFolding.try_dispatch`'s `group_read`
    /// (match_data_folding.rb:48/:83): a one-argument `match[key]` with a
    /// constant Integer/String/Symbol key on a `MatchData` receiver whose
    /// match is the frame's proven `$~` (`$~[key]`, `Regexp.last_match[key]`)
    /// or a local whose binding records the matched pattern's group facts
    /// (`m = str.match(re)`). Anywhere else, or for a group whose status the
    /// walk does not know, returns `None` so the call keeps the RBS answer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn match_data_group_read(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        recv_ty: TypeId,
        method: &str,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if method != "[]" || args.len() != 1 {
            return None;
        }
        if !self.match_data_receiver(interner, recv_ty) {
            return None;
        }
        let arg_ty = self.type_of(ast, args[0], env, interner);
        let key = match interner.get(arg_ty) {
            Type::Constant(Scalar::Int(n)) => ReadKey::Index(*n),
            Type::Constant(Scalar::Sym(name)) => ReadKey::Name(name.clone()),
            Type::Constant(Scalar::Str(name)) => ReadKey::Name(name.clone()),
            _ => return None,
        };
        let view = if self.last_match_read(ast, receiver, env, interner) {
            let proven = env
                .get("$~")
                .copied()
                .is_some_and(|ty| self.is_nominal_class(interner, ty, "MatchData"));
            if proven {
                Some(GroupView::Frame)
            } else {
                None
            }
        } else if let Node::LocalVariableRead { name, .. } = ast.get(receiver) {
            // The reference nil-strips a `MatchData | nil` receiver before
            // `MatchDataFolding` reads the local's match-call facts, so an
            // unguarded `m = str.match(re)` local resolves its group view on
            // the non-nil fragment just like a guarded one.
            if crate::match_facts::has_groups_known(env, name) {
                Some(GroupView::Local(name.clone()))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(view) = view {
            if let Some(ty) = self.read_group_from_view(view, key, env, interner) {
                return Some(ty);
            }
        }
        // The reference's `MatchDataFolding` returns nil (deferring to RBS)
        // when the group status is unknown or no view exists; the RBS
        // `(capture backref, ?nil) -> String` overload then answers `String`
        // for a one-argument constant capture key on a non-nil MatchData.
        Some(self.nominal_or_untyped("String", interner))
    }

    /// Whether `ty` is a `MatchData`, or a union of `MatchData` and `nil`
    /// whose non-nil fragment keeps the RBS `MatchData#[]` answer.
    fn match_data_receiver(&self, interner: &Interner, ty: TypeId) -> bool {
        if self.is_nominal_class(interner, ty, "MatchData") {
            return true;
        }
        let Type::Union(members) = interner.get(ty) else {
            return false;
        };
        let mut saw_match_data = false;
        let mut saw_nil = false;
        for &member in members {
            if self.is_nominal_class(interner, member, "MatchData") {
                saw_match_data = true;
            } else if matches!(interner.get(member), Type::Constant(Scalar::Nil))
                || self.is_nominal_class(interner, member, "NilClass")
            {
                saw_nil = true;
            } else {
                return false;
            }
        }
        saw_match_data && saw_nil
    }

    /// `MatchDataFolding.last_match_read?` (match_data_folding.rb:115): the
    /// receiver expression reads the frame's current match — `$~`, or a
    /// no-argument `Regexp.last_match` on the core `Regexp` class.
    fn last_match_read(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> bool {
        match ast.get(receiver) {
            Node::VariableRead { name, .. } => name == "$~",
            Node::Call {
                receiver: Some(inner),
                method,
                args,
                has_block: false,
                ..
            } if method == "last_match" && args.is_empty() => {
                let inner = *inner;
                let ty = self.type_of(ast, inner, env, interner);
                matches!(
                    interner.get(ty),
                    Type::Singleton(class) if self
                        .index
                        .class_name_for_id(*class)
                        .or_else(|| self.source.class_name_for_id(*class))
                        == Some("Regexp")
                )
            }
            _ => false,
        }
    }

    /// `RegexMatch.match_call_pattern` (regex_match.rb:465) for the lowered
    /// call `call_id`: the pattern source and extended flag of a block-free
    /// `str.match(re)` (`String#match` / `Symbol#match` on a receiver every
    /// member of which is a String or a Symbol) or `re.match(str)`
    /// (`Regexp#match`) with a literal regex and one or two plain positional
    /// arguments, or `None`.
    pub(crate) fn match_call_pattern_node(
        &self,
        ast: &LoweredAst,
        call_id: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<(String, bool)> {
        let Node::Call {
            receiver: Some(receiver),
            method,
            args,
            has_block,
            args_plain_positional,
            ..
        } = ast.get(call_id)
        else {
            return None;
        };
        let receiver = *receiver;
        let method = method.clone();
        let args = args.clone();
        let has_block = *has_block;
        let args_plain_positional = *args_plain_positional;
        self.match_call_pattern_parts(
            ast,
            receiver,
            &method,
            &args,
            args_plain_positional,
            has_block,
            env,
            interner,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn match_call_pattern_parts(
        &self,
        ast: &LoweredAst,
        receiver: NodeId,
        method: &str,
        args: &[NodeId],
        args_plain_positional: bool,
        has_block: bool,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<(String, bool)> {
        if method != "match" || has_block || !args_plain_positional {
            return None;
        }
        if !(1..=2).contains(&args.len()) {
            return None;
        }
        if let Node::RegexpLit { source, extended, .. } = ast.get(receiver) {
            return Some((source.clone(), *extended));
        }
        let receiver_ty = self.type_of(ast, receiver, env, interner);
        if !self.string_or_symbol_receiver(interner, receiver_ty) {
            return None;
        }
        match ast.get(args[0]) {
            Node::RegexpLit { source, extended, .. } => Some((source.clone(), *extended)),
            _ => None,
        }
    }

    /// `RegexMatch.string_or_symbol_receiver?` (regex_match.rb:500): every
    /// member of `ty` is a String or a Symbol.
    fn string_or_symbol_receiver(&self, interner: &Interner, ty: TypeId) -> bool {
        match interner.get(ty) {
            Type::Union(members) => members
                .iter()
                .all(|&member| self.string_or_symbol_receiver(interner, member)),
            Type::Refined { base, .. } => self.string_or_symbol_receiver(interner, *base),
            Type::Constant(Scalar::Str(_) | Scalar::BrokenStr(_) | Scalar::Sym(_)) => true,
            Type::Nominal { class, args } if args.is_empty() => matches!(
                self.index
                    .class_name_for_id(*class)
                    .or_else(|| self.source.class_name_for_id(*class)),
                Some("String" | "Symbol")
            ),
            _ => false,
        }
    }

    /// `i.clamp(min, max)` on a bare `Integer` / `Float` receiver, the
    /// two-scalar half of #861's `try_fold_unbounded_clamp`
    /// (`fold_unbounded_clamp_pair`). Both bounds must pin to constants of the
    /// receiver's own class; `clamp` then returns inside the bracket whatever
    /// the receiver's own value is. As upstream's `build_integer_range`, a
    /// one-point Integer bracket collapses to its Constant; a Float bracket
    /// stays a `FloatRange` (`Float[2.0..2.0]`).
    ///
    /// A reversed bracket, a mixed-class pair, a NaN bound, or any unpinned
    /// bound declines: the caller then answers the RBS `(A min, B max) ->
    /// (self | A | B)` union (`clamp_fallback_type`).
    pub(crate) fn clamp_pair_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let lo = self.range_endpoint(ast, lo_arg, env, interner)?;
        let hi = self.range_endpoint(ast, hi_arg, env, interner)?;
        match class_name {
            "Integer" => {
                let (Endpoint::Int(lo), Endpoint::Int(hi)) = (lo, hi) else {
                    return None;
                };
                if lo > hi {
                    return None;
                }
                Some(if lo == hi {
                    interner.intern(Type::Constant(Scalar::Int(lo)))
                } else {
                    interner.intern(Type::IntegerRange { min: Some(lo), max: Some(hi) })
                })
            }
            "Float" => {
                let (Endpoint::Float(lo), Endpoint::Float(hi)) = (lo, hi) else {
                    return None;
                };
                if lo > hi {
                    return None;
                }
                let range = FloatRangeScalar::new(lo, hi, false)?;
                Some(interner.intern(Type::FloatRange(range)))
            }
            _ => None,
        }
    }

    /// `i.clamp(range)` on a bare `Integer` / `Float` receiver (`class_name`),
    /// where every present end of the literal `arg` is a value of the
    /// receiver's own class.
    ///
    /// The reference answers it from one of two tiers. #861's
    /// `try_fold_unbounded_clamp` folds a closed or open, non-reversed,
    /// inclusive bracket with no NaN bound to the bounded carrier
    /// (`build_integer_range`: `Integer[1..9]`, `positive-int` for `1..`, the
    /// constant for `1..1`; `Float[1.0..]` for a Float receiver). Every
    /// bracket it declines — an exclusive end, a reversed bracket, a mixed
    /// endpoint class, a NaN bound — reaches the RBS `[A] (Range[A]) ->
    /// (self | A)` union (`clamp_fallback_type`).
    pub(crate) fn clamp_range_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        let ends = [range.lo, range.hi];
        // `clamp_bracket`: an exclusive range with an end raises at run time,
        // and the fold declines it, as it does a reversed bracket.
        let exclusive_end = range.exclude_end && range.hi.is_some();
        if exclusive_end {
            return None;
        }
        match class_name {
            "Integer" => {
                let mut ints = [None, None];
                for (slot, end) in ints.iter_mut().zip(ends) {
                    match end {
                        Some(Endpoint::Int(i)) => *slot = Some(i),
                        Some(Endpoint::Float(_)) => return None,
                        None => {}
                    }
                }
                let [lo, hi] = ints;
                if matches!((lo, hi), (Some(lo), Some(hi)) if lo > hi) {
                    return None;
                }
                Some(self.integer_range_result(lo, hi, interner))
            }
            "Float" => {
                let mut floats = [None, None];
                for (slot, end) in floats.iter_mut().zip(ends) {
                    match end {
                        Some(Endpoint::Float(f)) => *slot = Some(f),
                        Some(Endpoint::Int(_)) => return None,
                        None => {}
                    }
                }
                let [lo, hi] = floats;
                let lo = lo.unwrap_or(f64::NEG_INFINITY);
                let hi = hi.unwrap_or(f64::INFINITY);
                if lo > hi {
                    return None;
                }
                let range = FloatRangeScalar::new(lo, hi, false)?;
                Some(interner.intern(Type::FloatRange(range)))
            }
            _ => None,
        }
    }

    /// The RBS fallback for a `clamp` the folds declined: `(A min, B max) ->
    /// (self | A | B)` for a pair, `[A] (Range[A]) -> (self | A)` for a
    /// range literal. Only pinned numeric arguments are read; `nil`, unpinned
    /// values and non-numeric arguments decline so the call stays silent like
    /// the reference's untyped envelope.
    pub(crate) fn clamp_fallback_type(
        &self,
        class_name: &str,
        ast: &LoweredAst,
        args: &[NodeId],
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        if !matches!(class_name, "Integer" | "Float") {
            return None;
        }
        let self_ty = self.nominal_or_untyped(class_name, interner);
        let mut members = vec![self_ty];
        match args {
            [only] => {
                let arg_ty = self.type_of(ast, *only, env, interner);
                match interner.get(arg_ty).clone() {
                    Type::Constant(Scalar::Range(range)) => {
                        let mut saw_endpoint = false;
                        for endpoint in [range.begin(), range.end()].into_iter().flatten() {
                            saw_endpoint = true;
                            let name = match endpoint {
                                Scalar::Int(_) => "Integer",
                                Scalar::Float(_) => "Float",
                                _ => return None,
                            };
                            members.push(self.nominal_or_untyped(name, interner));
                        }
                        if !saw_endpoint {
                            return None;
                        }
                    }
                    // A non-literal range whose element type the port knows
                    // (`1..x` reads `Range[Integer]`; `0.0..Float::NAN`
                    // reads `Range[Float]`): the RBS `[A] (Range[A]) ->
                    // (self | A)` binds A from that element.
                    Type::Nominal { class, args } if args.len() == 1 => {
                        let is_range = self
                            .index
                            .class_name_for_id(class)
                            .or_else(|| self.source.class_name_for_id(class))
                            == Some("Range");
                        if !is_range {
                            return None;
                        }
                        let elem = args[0];
                        let name = match interner.get(elem) {
                            Type::Nominal { class, args } if args.is_empty() => self
                                .index
                                .class_name_for_id(*class)
                                .or_else(|| self.source.class_name_for_id(*class)),
                            Type::Constant(Scalar::Int(_) | Scalar::BigInt(_)) => {
                                Some("Integer")
                            }
                            Type::Constant(Scalar::Float(_)) => Some("Float"),
                            _ => None,
                        }?;
                        if !matches!(name, "Integer" | "Float") {
                            return None;
                        }
                        members.push(self.nominal_or_untyped(name, interner));
                    }
                    _ => return None,
                }
                Some(rigor_types::Algebra::union(interner, &members))
            }
            [lo, hi] => {
                for &arg in [lo, hi] {
                    let arg_ty = self.type_of(ast, arg, env, interner);
                    match interner.get(arg_ty) {
                        Type::Constant(Scalar::Int(_) | Scalar::Float(_)) => {
                            members.push(arg_ty);
                        }
                        Type::Nominal { class, args } if args.is_empty() => {
                            let name = self
                                .index
                                .class_name_for_id(*class)
                                .or_else(|| self.source.class_name_for_id(*class));
                            if matches!(name, Some("Integer" | "Float")) {
                                members.push(arg_ty);
                            } else {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
                Some(rigor_types::Algebra::union(interner, &members))
            }
            _ => None,
        }
    }

    /// `IntegerRange#clamp(min, max)` (`range_clamp`): intersect the
    /// receiver's bracket with the argument bracket. An empty intersection or
    /// a reversed pair declines to the RBS union fallback.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn clamp_integer_range_pair(
        &self,
        recv_min: Option<i64>,
        recv_max: Option<i64>,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let (Endpoint::Int(lo), Endpoint::Int(hi)) = (
            self.range_endpoint(ast, lo_arg, env, interner)?,
            self.range_endpoint(ast, hi_arg, env, interner)?,
        ) else {
            return None;
        };
        if lo > hi {
            return None;
        }
        let new_min = Some(recv_min.map_or(lo, |r| r.max(lo)));
        let new_max = Some(recv_max.map_or(hi, |r| r.min(hi)));
        if let (Some(a), Some(b)) = (new_min, new_max) {
            if a > b {
                return None;
            }
        }
        Some(self.integer_range_result(new_min, new_max, interner))
    }

    /// `IntegerRange#clamp(range)` (`try_fold_clamp_range`): the one-argument
    /// twin of [`Self::clamp_integer_range_pair`], keeping the receiver's own
    /// bound on an open side.
    pub(crate) fn clamp_integer_range_range(
        &self,
        recv_min: Option<i64>,
        recv_max: Option<i64>,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        if range.exclude_end && range.hi.is_some() {
            return None;
        }
        let mut ends = [None, None];
        for (slot, end) in ends.iter_mut().zip([range.lo, range.hi]) {
            match end {
                Some(Endpoint::Int(i)) => *slot = Some(i),
                Some(Endpoint::Float(_)) => return None,
                None => {}
            }
        }
        let [lo, hi] = ends;
        if matches!((lo, hi), (Some(l), Some(h)) if l > h) {
            return None;
        }
        let new_min = match lo {
            Some(l) => Some(recv_min.map_or(l, |r| r.max(l))),
            None => recv_min,
        };
        let new_max = match hi {
            Some(h) => Some(recv_max.map_or(h, |r| r.min(h))),
            None => recv_max,
        };
        if let (Some(a), Some(b)) = (new_min, new_max) {
            if a > b {
                return None;
            }
        }
        Some(self.integer_range_result(new_min, new_max, interner))
    }

    /// `FloatRange#clamp(min, max)` (`try_fold_ternary_float_range`): the
    /// reference's `float_range_clamp`, keeping the receiver's tighter end and
    /// exclusivity.
    pub(crate) fn clamp_float_range_pair(
        &self,
        recv: FloatRangeScalar,
        ast: &LoweredAst,
        lo_arg: NodeId,
        hi_arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let lo = Self::real_endpoint_f64(self.range_endpoint(ast, lo_arg, env, interner)?)?;
        let hi = Self::real_endpoint_f64(self.range_endpoint(ast, hi_arg, env, interner)?)?;
        if lo > hi {
            return None;
        }
        self.float_range_clamp_result(recv, Some(lo), Some(hi), interner)
    }

    /// `FloatRange#clamp(range)` (`try_fold_clamp_range`): the one-argument
    /// twin, accepting Integer or Float bracket ends.
    pub(crate) fn clamp_float_range_range(
        &self,
        recv: FloatRangeScalar,
        ast: &LoweredAst,
        arg: NodeId,
        env: &TypeEnv,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let range = self.literal_range(ast, arg, env, interner)?;
        if range.exclude_end && range.hi.is_some() {
            return None;
        }
        let lower = match range.lo {
            Some(end) => Some(Self::real_endpoint_f64(end)?),
            None => None,
        };
        let upper = match range.hi {
            Some(end) => Some(Self::real_endpoint_f64(end)?),
            None => None,
        };
        if let (Some(lo), Some(hi)) = (lower, upper) {
            if lo > hi {
                return None;
            }
        }
        self.float_range_clamp_result(recv, lower, upper, interner)
    }

    fn real_endpoint_f64(end: Endpoint) -> Option<f64> {
        match end {
            Endpoint::Int(i) => Some(i as f64),
            Endpoint::Float(f) if !f.is_nan() => Some(f),
            Endpoint::Float(_) => None,
        }
    }

    fn float_range_clamp_result(
        &self,
        recv: FloatRangeScalar,
        min_arg: Option<f64>,
        max_arg: Option<f64>,
        interner: &mut Interner,
    ) -> Option<TypeId> {
        let new_min = match min_arg {
            None => recv.min_value(),
            Some(m) => recv.min_value().max(m),
        };
        let (new_max, exclusive) = match max_arg {
            Some(m) if m < recv.canonical_max() => (m, false),
            _ => (recv.max_value(), recv.exclude_end()),
        };
        let upper = if exclusive { prev_float(new_max) } else { new_max };
        if new_min > upper {
            return None;
        }
        let range = FloatRangeScalar::new(new_min, new_max, exclusive)?;
        Some(interner.intern(Type::FloatRange(range)))
    }

    fn integer_range_result(
        &self,
        min: Option<i64>,
        max: Option<i64>,
        interner: &mut Interner,
    ) -> TypeId {
        match (min, max) {
            (Some(lo), Some(hi)) if lo == hi => {
                interner.intern(Type::Constant(Scalar::Int(lo)))
            }
            (min, max) => interner.intern(Type::IntegerRange { min, max }),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{CoreIndex, Interner, SourceIndex, TypeEnv, Typer};
    use rigor_parse::{lower, parse, Node};

    /// The type of the LAST call with an explicit-or-implicit receiver in `src`.
    fn ty_of_last_call(src: &str) -> String {
        let ast = lower(&parse(src.as_bytes()));
        let index = CoreIndex::new();
        let source = SourceIndex::build(&ast, &index);
        let typer = Typer::with_source(&index, &source);
        let mut i = Interner::new();
        let env = TypeEnv::new();
        let call_id = ast
            .iter()
            .filter_map(|(id, n)| matches!(n, Node::Call { .. }).then_some(id))
            .last()
            .unwrap();
        let ty = typer.type_of(&ast, call_id, &env, &mut i);
        rigor_types::describe(&i, ty)
    }

    // `describe` renders a core Nominal by id (Integer = Class<1>, Float =
    // Class<2>) and an `IntegerRange` as `(min..max)`.
    const INTEGER: &str = "Class<1>";
    const FLOAT: &str = "Class<2>";
    const UNTYPED: &str = "Dynamic[top]";

    #[test]
    fn rand_over_an_integer_literal_range_reads_the_interval() {
        assert_eq!(ty_of_last_call("rand(1..6)\n"), "(1..6)");
        assert_eq!(ty_of_last_call("rand(1...2)\n"), "(1..1)");
        assert_eq!(ty_of_last_call("rand(-3..-1)\n"), "(-3..-1)");
        assert_eq!(ty_of_last_call("Random.rand(1..6)\n"), "(1..6)");
    }

    #[test]
    fn rand_reads_float_ranges_and_declines_the_rest() {
        assert_eq!(ty_of_last_call("rand(1.0..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand(1.0...2.0)\n"), "(1.0...2.0)");
        assert_eq!(ty_of_last_call("rand(0.0...1.0)\n"), "(0.0...1.0)");
        assert_eq!(ty_of_last_call("rand(1..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand(1.0..2)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand(1.0..1.0)\n"), "(1.0..1.0)");
        assert_eq!(ty_of_last_call("Random.rand(1.0..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("Random.rand(1.0..2)\n"), "(1.0..2.0)");
        for src in [
            "rand(1..)\n",
            "rand(..6)\n",
            "rand(5..1)\n",
            "rand(1...1)\n",
            "rand(-9223372036854775808...-9223372036854775808)\n",
            "rand(1.0...1.0)\n",
            "rand(1.0..Float::INFINITY)\n",
            "rand('a'..'z')\n",
            "rand(2**70..2**71)\n",
            "Random.rand(5..1)\n",
            "Random.rand(1..)\n",
        ] {
            assert_eq!(ty_of_last_call(src), UNTYPED, "{src}");
        }
    }

    #[test]
    fn clamp_over_a_same_class_range() {
        // #861's fold: the bounded bracket, the constant for a one-point one.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1..9)\n"), "(1..9)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1..)\n"), "(1..)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(4..4)\n"), "Constant[4]");
        // The fold declines; the RBS `self | A` joins to the bare class.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1...9)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(9..1)\n"), INTEGER);
        assert_eq!(ty_of_last_call("rand.clamp(1.0...2.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("rand.clamp(2.0..1.0)\n"), FLOAT);
        // `Float::NAN` types a bare `Float` in the port, not a pinned end:
        // the literal is `Range[Float]`, so the RBS fallback binds A=Float.
        assert_eq!(ty_of_last_call("rand.clamp(0.0..Float::NAN)\n"), FLOAT);
        // A folded Float bracket is the new Float range carrier.
        assert_eq!(ty_of_last_call("rand.clamp(1.0..2.0)\n"), "(1.0..2.0)");
        assert_eq!(ty_of_last_call("rand.clamp(1.0..)\n"), "(1.0..Infinity)");
        assert_eq!(ty_of_last_call("rand.clamp(..2.0)\n"), "(-Infinity..2.0)");
        assert_eq!(
            ty_of_last_call("rand.clamp(1.0..Float::INFINITY)\n"),
            "(1.0..Infinity)"
        );
        // A mixed bracket reaches the RBS `self | A` union.
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1.0..9.0)\n"),
            "Class<1> | Class<2>"
        );
        assert_eq!(
            ty_of_last_call("rand.clamp(1..9)\n"),
            "Class<1> | Class<2>"
        );
        // A value-pinned receiver folds through the scalar clamp fold.
        assert_eq!(ty_of_last_call("5.clamp(1..9)\n"), "Constant[5]");
    }

    #[test]
    fn clamp_over_an_integer_scalar_pair() {
        // #861's `fold_unbounded_clamp_pair`: the bounded bracket, and the
        // constant for a one-point one.
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1, 9)\n"), "(1..9)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(-3, -1)\n"), "(-3..-1)");
        assert_eq!(ty_of_last_call("Integer.sqrt(5).clamp(1, 1)\n"), "Constant[1]");
        // The fold declines a reversed bracket; the RBS `self | A | B`
        // union carries the receiver class and both literal bounds.
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(9, 1)\n"),
            "Class<1> | Constant[1] | Constant[9]"
        );
    }

    #[test]
    fn clamp_pair_declines_bignum_unpinned_and_nil_bounds() {
        for src in [
            // The two-scalar form has no nil one-sided spelling in the fold.
            "Integer.sqrt(5).clamp(nil, 9)\n",
            // Bignum endpoints do not fit the port's i64 IntegerRange.
            "Integer.sqrt(5).clamp(2**70, 2**71)\n",
            // An unpinned end is not a static bracket.
            "def c(x)\n  Integer.sqrt(5).clamp(1, x)\nend\n",
        ] {
            assert_eq!(ty_of_last_call(src), UNTYPED, "{src}");
        }
        // A mixed bracket is the RBS `self | A | B` union.
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1.0, 9.0)\n"),
            "Class<1> | Constant[1] | Constant[9]"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9.0)\n"),
            "Class<1> | Constant[1] | Constant[9]"
        );
        // A Float bracket is the Float range carrier; a mixed Float pair is
        // the RBS union.
        assert_eq!(ty_of_last_call("rand.clamp(1.0, 2.0)\n"), "(1.0..2.0)");
        assert_eq!(
            ty_of_last_call("rand.clamp(2.0, 1.0)\n"),
            "Class<2> | Constant[1] | Constant[2]"
        );
        assert_eq!(
            ty_of_last_call("rand.clamp(1, 2)\n"),
            "Class<2> | Constant[1] | Constant[2]"
        );
    }

    #[test]
    fn clamp_chains_intersect_the_bracket_on_bounded_receivers() {
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(2, 5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1..9).clamp(2, 5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(2..5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1..9).clamp(2..5)\n"),
            "(2..5)"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(5, 5)\n"),
            "Constant[5]"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1, 9).clamp(10, 20)\n"),
            "Class<1> | Constant[10] | Constant[20]"
        );
        assert_eq!(
            ty_of_last_call("Integer.sqrt(5).clamp(1..9).clamp(9..1)\n"),
            INTEGER
        );
        assert_eq!(
            ty_of_last_call("rand(1.0..2.0).clamp(1.5, 3.0)\n"),
            "(1.5..2.0)"
        );
        assert_eq!(
            ty_of_last_call("rand(1.0..2.0).clamp(0.0..1.5)\n"),
            "(1.0..1.5)"
        );
        assert_eq!(
            ty_of_last_call("rand(1.0..2.0).clamp(5.0, 6.0)\n"),
            "Class<2> | Constant[5] | Constant[6]"
        );
    }

    #[test]
    fn random_instance_rand_selects_the_overload_by_argument_shape() {
        assert_eq!(ty_of_last_call("Random.new.rand(1..6)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Random.new.rand(1.0..2.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("Random.new.rand(5)\n"), INTEGER);
        assert_eq!(ty_of_last_call("Random.new.rand(1.0)\n"), FLOAT);
        assert_eq!(ty_of_last_call("Random.new.rand\n"), FLOAT);
    }

    /// A project `def rand` / `def clamp` in any form stands in for a
    /// redefinition: the folds decline.
    #[test]
    fn a_file_local_redefinition_declines_the_folds() {
        assert_eq!(
            ty_of_last_call("class Random\n  def self.rand(x) = x\nend\nRandom.rand(1..6)\n"),
            UNTYPED
        );
        assert_eq!(
            ty_of_last_call("class Integer\n  def clamp(r) = r\nend\nInteger.sqrt(5).clamp(1..9)\n"),
            UNTYPED
        );
        assert_eq!(
            ty_of_last_call("class Integer\n  def clamp(a, b) = a\nend\nInteger.sqrt(5).clamp(1, 9)\n"),
            UNTYPED
        );
    }
}
