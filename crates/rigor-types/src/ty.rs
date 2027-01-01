//! Scalar literals, newtype identifiers, and the interned `Type` carrier set.
//!
//! Grounded in `docs/type-specification/value-lattice.md` and `special-types.md`.
//! Per ADR-0005/0019: the carrier is interned behind a copyable [`TypeId`];
//! literal scalar payloads are kept inline rather than interned.

use std::cmp::Ordering;

/// A copyable handle into the type interner. Cheap to copy and compare.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct TypeId(pub(crate) u32);

impl TypeId {
    /// The raw interner index. Exposed for deterministic ordering / debugging.
    pub fn index(self) -> u32 {
        self.0
    }
}

/// Identifier of a nominal class (`Integer`, `String`, a user class, ...).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ClassId(pub u32);

/// Identifier of a refinement predicate (`non-empty-string`, `positive-int`, ...).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct RefinementId(pub u32);

impl RefinementId {
    /// `:decimal_int` — `/\A-?\d+\z/` — the predicate the reference's
    /// `integer_to_s_projection` puts on its `String` answer for
    /// `Integer#to_s` / `Integer#inspect` (`shape_dispatch.rb`). On a
    /// `String` base the reference's `Refined::CANONICAL_NAMES` renders it
    /// `decimal-int-string`. The only refinement the port mints today
    /// (rigor-rs#696).
    pub const DECIMAL_INT: Self = Self(0);

    /// Internal marker for a value whose nil-freeness comes from reading past
    /// core RBS `%a{implicitly-returns-nil}` rather than from its class — the
    /// port's carrier-shaped stand-in for the reference's `OptimisticOrigin`
    /// side channel. It has no canonical display name, so user-facing output
    /// erases to the base exactly like the reference's unmarked type; flow
    /// narrowing does not treat the wrapper as a proof-shaped nominal.
    pub const OPTIMISTIC_NIL_FREE: Self = Self(1);

    /// Internal truthiness marker for a non-nilable RBS return whose concrete
    /// class the port cannot intern (rigor-rs#1258). The base is `Dynamic[top]`
    /// so dispatch stays silent; narrowing reads the marker as always truthy
    /// and branch certainty proves the falsey edge unreachable.
    pub const RBS_TRUTHY: Self = Self(2);

    /// Internal falsey marker for an RBS return proven to hold only `nil` /
    /// `false` (rigor-rs#1258). Mirror of [`Self::RBS_TRUTHY`].
    pub const RBS_FALSEY: Self = Self(3);

    /// Internal truthiness-only marker for an unrepresentable static RBS type
    /// whose `nil?` answer is not known (e.g. `BasicObject`). Like
    /// [`Self::RBS_TRUTHY`] it proves the truthy edge and keeps dispatch
    /// silent, but it does NOT fold `nil?` or chain `to_s` (rigor-rs#1381).
    pub const STATIC_TRUTHY: Self = Self(4);

    /// Internal falsey-only twin of [`Self::STATIC_TRUTHY`] (rigor-rs#1381).
    pub const STATIC_FALSEY: Self = Self(5);

    /// Internal marker for a broken-UTF-8 String literal the Phase 2.4 floor
    /// made fully gradual (`Dynamic[top]`). Its base is `untyped`, so it
    /// dispatches nothing; the one pin-safe answer (`String#valid_encoding?`)
    /// is gated on the marker in `call_dispatch` so the broken-String
    /// pin-safety guard keeps every fold method silent.
    pub const BROKEN_STRING_FLOOR: Self = Self(6);

    /// The reference's `Refined::CANONICAL_NAMES` — a registered
    /// `(base class name, predicate)` pair prints its kebab-case name
    /// through `describe`; unregistered pairs fall back to the
    /// `base & predicate?` operator form. The port mints only the
    /// `("String", :decimal_int)` pair today.
    pub fn canonical_name(base_class: &str, predicate: Self) -> Option<&'static str> {
        match (base_class, predicate) {
            ("String", Self::DECIMAL_INT) => Some("decimal-int-string"),
            _ => None,
        }
    }
}

/// URI of a registered higher-kinded type constructor (ADR-20), e.g.
/// `json::value`. Stored as an owned string; the defunctionalised constructor
/// is resolved through the HKT registry elsewhere.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct HktUri(pub String);

/// A Ruby `Range` literal value, mirroring the reference's
/// `Type::Constant<Range>` (`ExpressionTyper#type_of_range`).
///
/// The endpoints are the static literal values the reference's
/// `static_range_endpoint` accepts — Integer (i64 or Bignum), Float, String —
/// or `None` for a beginless / endless range. A `Range` is carried only when
/// the reference would build it (`Range.new` raises `ArgumentError` on an
/// incompatible endpoint pair, which declines to `Nominal[Range]`).
#[derive(Clone, Debug)]
pub struct RangeScalar {
    pub begin: Option<Box<Scalar>>,
    pub end: Option<Box<Scalar>>,
    pub exclude_end: bool,
}

impl RangeScalar {
    /// Build a static range from two endpoint values, declining any endpoint
    /// shape `static_range_endpoint` cannot produce or any pair Ruby's
    /// `Range.new` refuses to construct.
    pub fn new(begin: Option<Scalar>, end: Option<Scalar>, exclude_end: bool) -> Option<Self> {
        if let Some(b) = &begin {
            if !is_range_endpoint(b) {
                return None;
            }
        }
        if let Some(e) = &end {
            if !is_range_endpoint(e) {
                return None;
            }
        }
        if let (Some(b), Some(e)) = (&begin, &end) {
            if !range_endpoints_compatible(b, e) {
                return None;
            }
        }
        Some(Self {
            begin: begin.map(Box::new),
            end: end.map(Box::new),
            exclude_end,
        })
    }

    pub fn begin(&self) -> Option<&Scalar> {
        self.begin.as_deref()
    }

    pub fn end(&self) -> Option<&Scalar> {
        self.end.as_deref()
    }

    pub fn exclude_end(&self) -> bool {
        self.exclude_end
    }
}

/// The endpoint kinds `ExpressionTyper#static_range_endpoint` accepts:
/// Integer, Float, String (the port carries Bignums as `BigInt` and
/// non-UTF-8 strings as `BrokenStr`).
fn is_range_endpoint(s: &Scalar) -> bool {
    match s {
        Scalar::Int(_) | Scalar::BigInt(_) | Scalar::Str(_) | Scalar::BrokenStr(_) => true,
        Scalar::Float(f) => !f.is_nan(),
        _ => false,
    }
}

/// Whether Ruby can construct a `Range` from two non-nil endpoints:
/// Integer/Float compare across the numeric tower, String compares with
/// String, and anything else raises `ArgumentError: bad value for range`.
fn range_endpoints_compatible(left: &Scalar, right: &Scalar) -> bool {
    let numeric = |s: &Scalar| matches!(s, Scalar::Int(_) | Scalar::BigInt(_) | Scalar::Float(_));
    (numeric(left) && numeric(right))
        || (matches!(left, Scalar::Str(_) | Scalar::BrokenStr(_))
            && matches!(right, Scalar::Str(_) | Scalar::BrokenStr(_)))
}

impl PartialEq for RangeScalar {
    fn eq(&self, other: &Self) -> bool {
        self.exclude_end == other.exclude_end
            && self.begin == other.begin
            && self.end == other.end
    }
}

impl Eq for RangeScalar {}

impl std::hash::Hash for RangeScalar {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.exclude_end.hash(state);
        self.begin.hash(state);
        self.end.hash(state);
    }
}

impl PartialOrd for RangeScalar {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RangeScalar {
    fn cmp(&self, other: &Self) -> Ordering {
        self.exclude_end
            .cmp(&other.exclude_end)
            .then_with(|| self.begin.cmp(&other.begin))
            .then_with(|| self.end.cmp(&other.end))
    }
}

/// `Float#prev_float` (Ruby 4.0): the neighbouring double toward `-∞`.
pub fn prev_float(f: f64) -> f64 {
    if f.is_nan() || f == f64::NEG_INFINITY {
        return f;
    }
    if f == 0.0 {
        // `0.0.prev_float` is the smallest negative subnormal.
        return f64::from_bits(0x8000_0000_0000_0001);
    }
    let bits = f.to_bits();
    if f > 0.0 {
        f64::from_bits(bits - 1)
    } else {
        f64::from_bits(bits + 1)
    }
}

/// A bounded float range carrier (`Float[1.0..2.0]`), mirroring the
/// reference's `Type::FloatRange` (ADR-109 WD4). Bounds are non-NaN doubles;
/// `±Float::INFINITY` are ordinary bounds. The range may exclude its end
/// (`0.0...1.0`) and never its beginning.
#[derive(Clone, Copy, Debug)]
pub struct FloatRangeScalar {
    min: f64,
    max: f64,
    exclude_end: bool,
}

impl FloatRangeScalar {
    /// Build a bounded float range, declining NaN bounds and an empty range
    /// (`min > canonical_max`). `-0.0` and `0.0` normalize to one spelling.
    pub fn new(min: f64, max: f64, exclude_end: bool) -> Option<Self> {
        if min.is_nan() || max.is_nan() {
            return None;
        }
        let min = if min == 0.0 { 0.0 } else { min };
        let max = if max == 0.0 { 0.0 } else { max };
        let range = Self { min, max, exclude_end };
        (range.min <= range.canonical_max()).then_some(range)
    }

    pub fn min_value(&self) -> f64 {
        self.min
    }

    pub fn max_value(&self) -> f64 {
        self.max
    }

    pub fn exclude_end(&self) -> bool {
        self.exclude_end
    }

    /// The greatest double the range contains: `max.prev_float` when the end
    /// is excluded, else `max`.
    pub fn canonical_max(&self) -> f64 {
        if self.exclude_end {
            prev_float(self.max)
        } else {
            self.max
        }
    }
}

impl PartialEq for FloatRangeScalar {
    fn eq(&self, other: &Self) -> bool {
        self.min.to_bits() == other.min.to_bits()
            && self.max.to_bits() == other.max.to_bits()
            && self.exclude_end == other.exclude_end
    }
}

impl Eq for FloatRangeScalar {}

impl std::hash::Hash for FloatRangeScalar {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.min.to_bits().hash(state);
        self.max.to_bits().hash(state);
        self.exclude_end.hash(state);
    }
}

impl PartialOrd for FloatRangeScalar {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FloatRangeScalar {
    fn cmp(&self, other: &Self) -> Ordering {
        self.min
            .total_cmp(&other.min)
            .then_with(|| self.max.total_cmp(&other.max))
            .then_with(|| self.exclude_end.cmp(&other.exclude_end))
    }
}

/// A static Ruby `Regexp` value (`Regexp.new("a")` / `Regexp.new("a", 2)`),
/// mirroring the reference's `Type::Constant<Regexp>` (`meta_introspection.rb`
/// `regexp_new_lift`). The source is the pattern string as written (Ruby
/// `Regexp#source`), options is the normalized option bitmask
/// (`IGNORECASE=1 | EXTENDED=2 | MULTILINE=4 | FIXEDENCODING=16 | NOENCODING=32`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RegexpScalar {
    pub source: String,
    pub options: i64,
}

impl RegexpScalar {
    pub fn new(source: String, options: i64) -> Self {
        Self { source, options }
    }

    pub fn casefold(&self) -> bool {
        self.options & 1 != 0
    }

    pub fn fixed_encoding(&self) -> bool {
        self.options & 16 != 0
    }

    /// Ruby `Regexp#to_s`: the option group plus the pattern, with enabled
    /// letters in `m`, `i`, `x` order and disabled letters after `-` in the
    /// same order (`(?-mix:a)`, `(?x-mi:a)`, `(?mix:a)`).
    pub fn to_s(&self) -> String {
        let mut on = String::new();
        let mut off = String::new();
        for (bit, ch) in [(4, 'm'), (1, 'i'), (2, 'x')] {
            if self.options & bit != 0 {
                on.push(ch);
            } else {
                off.push(ch);
            }
        }
        if off.is_empty() {
            format!("(?{on}:{})", self.source)
        } else {
            format!("(?{on}-{off}:{})", self.source)
        }
    }

    /// Ruby `Regexp#inspect`: `/source/` plus the flag letters in `m`, `i`,
    /// `x`, `n` order (`/a/`, `/a/mi`, `/a/mn`).
    pub fn inspect(&self) -> String {
        let mut flags = String::new();
        for (bit, ch) in [(4, 'm'), (1, 'i'), (2, 'x'), (32, 'n')] {
            if self.options & bit != 0 {
                flags.push(ch);
            }
        }
        let escaped = self.source.replace('/', "\\/");
        format!("/{escaped}/{flags}")
    }

    /// Ruby `Regexp#names`: named capture group names in order of first
    /// appearance, deduplicated (`(?<x>a)` -> `["x"]`).
    pub fn names(&self) -> Vec<String> {
        let chars: Vec<char> = self.source.chars().collect();
        let mut out: Vec<String> = Vec::new();
        let mut i = 0;
        let mut in_class = false;
        while i < chars.len() {
            let c = chars[i];
            if c == '\\' {
                i += 2;
                continue;
            }
            if in_class {
                if c == ']' {
                    in_class = false;
                }
                i += 1;
                continue;
            }
            if c == '[' {
                in_class = true;
                i += 1;
                continue;
            }
            if c == '(' && i + 1 < chars.len() && chars[i + 1] == '?' {
                let mut j = i + 2;
                let mut end = None;
                if j < chars.len() && chars[j] == '<' {
                    if j + 1 < chars.len() && (chars[j + 1] == '=' || chars[j + 1] == '!') {
                        i = j + 2;
                        continue;
                    }
                    j += 1;
                    let start = j;
                    while j < chars.len() && chars[j] != '>' {
                        j += 1;
                    }
                    if j < chars.len() && j > start {
                        end = Some((start, j));
                    }
                } else if j < chars.len() && chars[j] == '\'' {
                    j += 1;
                    let start = j;
                    while j < chars.len() && chars[j] != '\'' {
                        j += 1;
                    }
                    if j < chars.len() && j > start {
                        end = Some((start, j));
                    }
                }
                if let Some((start, stop)) = end {
                    let name: String = chars[start..stop].iter().collect();
                    if !out.contains(&name) {
                        out.push(name);
                    }
                    i = stop + 1;
                    continue;
                }
            }
            i += 1;
        }
        out
    }
}

/// A value-pinned non-scalar constant the port does not fold in Rust but whose
/// reference carrier is `Type::Constant<value>` (`Set.new`, `Pathname.new`,
/// `Date.new`). It carries its runtime class name (used for RBS dispatch and
/// truthiness) and Ruby `inspect` spelling (used for display).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpaqueScalar {
    pub class: &'static str,
    pub repr: String,
}

impl OpaqueScalar {
    pub fn new(class: &'static str, repr: String) -> Self {
        Self { class, repr }
    }
}

/// A scalar literal, carried inline (not interned) per ADR-0005.
///
/// `Float` carries an `f64`; to keep `Type` totally `Eq`/`Hash`/`Ord` for
/// hash-consing and canonical union ordering, the float is compared and hashed
/// by its raw bits (see [`Type`]'s manual trait impls), so e.g. two `NaN`s with
/// the same bit pattern are considered equal here.
#[derive(Clone, Debug)]
pub enum Scalar {
    Int(i64),
    /// An Integer literal that does not fit `i64` (a Ruby Bignum), carried as
    /// its signed decimal spelling. Ruby Integers are arbitrary precision and
    /// the reference pins the literal VALUE (`Constant[99999999999999999999]`);
    /// the spelling round-trips the value for witness rendering and equality
    /// without an arbitrary-precision dependency. Arithmetic folds that
    /// cannot produce the exact spelling decline it — predicates, ordering and
    /// decimal-shifting folds do not (rigor-rs#194, rigor-rs#682).
    BigInt(String),
    Str(String),
    /// A UTF-8 String literal whose bytes are NOT valid UTF-8 (`"\xFF"`,
    /// `"\xE3\x81"`) — Ruby's broken-coderange String. The reference pins the
    /// real Ruby value (`Constant["\xFF"]`), so the port carries the exact
    /// bytes: a lossy decode would make `"\xFF" == "\xFE"` fold `true`
    /// (rigor-rs#280). Invariant: the bytes are never valid UTF-8 — build one
    /// through [`Scalar::string_from_bytes`], which yields `Str` otherwise.
    /// Only byte-faithful folds (`==`, `+`, `length`, …) compute on it; every
    /// other fold declines.
    BrokenStr(Vec<u8>),
    Sym(String),
    Bool(bool),
    Nil,
    Float(f64),
    /// A static Ruby `Range` literal (`1..3`, `1...3`, `"a".."c"`, `1..`).
    Range(RangeScalar),
    /// A static Ruby `Regexp` value (`Regexp.new("a")`).
    Regexp(RegexpScalar),
    /// A pinned `Set` / `Pathname` / `Date` constant the port carries only for
    /// truthiness, RBS dispatch and silence on unenumerable receivers.
    Opaque(OpaqueScalar),
}

impl Scalar {
    /// A small, stable discriminant tag for ordering across scalar variants.
    fn tag(&self) -> u8 {
        match self {
            Scalar::Nil => 0,
            Scalar::Bool(_) => 1,
            Scalar::Int(_) => 2,
            Scalar::Float(_) => 3,
            Scalar::Str(_) => 4,
            Scalar::Sym(_) => 5,
            Scalar::BigInt(_) => 6,
            Scalar::BrokenStr(_) => 7,
            Scalar::Range(_) => 8,
            Scalar::Regexp(_) => 9,
            Scalar::Opaque(_) => 10,
        }
    }

    /// The Ruby core class name of a value-pinned scalar for the reference's
    /// `constant_class_name` / `CONSTANT_CLASSES` table (`receiver_predicates`):
    /// only the eight scalar classes whose constants the reference's
    /// `call.undefined-method` enumerates. `Regexp` / `Opaque` constants are
    /// NOT in that table, so the reference treats them as non-enumerable
    /// receivers and stays silent on them.
    pub fn constant_class_name(&self) -> Option<&'static str> {
        match self {
            Scalar::Int(_) | Scalar::BigInt(_) => Some("Integer"),
            Scalar::Str(_) | Scalar::BrokenStr(_) => Some("String"),
            Scalar::Sym(_) => Some("Symbol"),
            Scalar::Bool(true) => Some("TrueClass"),
            Scalar::Bool(false) => Some("FalseClass"),
            Scalar::Nil => Some("NilClass"),
            Scalar::Float(_) => Some("Float"),
            Scalar::Range(_) => Some("Range"),
            Scalar::Regexp(_) | Scalar::Opaque(_) => None,
        }
    }

    /// The String constant whose content is exactly `bytes`: `Str` when they
    /// are valid UTF-8, [`Scalar::BrokenStr`] otherwise.
    pub fn string_from_bytes(bytes: Vec<u8>) -> Scalar {
        match String::from_utf8(bytes) {
            Ok(s) => Scalar::Str(s),
            Err(e) => Scalar::BrokenStr(e.into_bytes()),
        }
    }

    /// The String constant a lowered string literal denotes: `Str(value)`, or
    /// [`Scalar::BrokenStr`] over `broken` (the exact bytes) when the literal
    /// is not valid UTF-8 (rigor-rs#280).
    pub fn string_lit(value: &str, broken: Option<&[u8]>) -> Scalar {
        match broken {
            Some(bytes) => Scalar::BrokenStr(bytes.to_vec()),
            None => Scalar::Str(value.to_owned()),
        }
    }

    /// A String constant's content bytes (`Str` or `BrokenStr`), `None` for
    /// any other scalar.
    pub fn string_bytes(&self) -> Option<&[u8]> {
        match self {
            Scalar::Str(s) => Some(s.as_bytes()),
            Scalar::BrokenStr(b) => Some(b),
            _ => None,
        }
    }
}

impl PartialEq for Scalar {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Scalar::Int(a), Scalar::Int(b)) => a == b,
            (Scalar::BigInt(a), Scalar::BigInt(b)) => a == b,
            (Scalar::Str(a), Scalar::Str(b)) => a == b,
            (Scalar::BrokenStr(a), Scalar::BrokenStr(b)) => a == b,
            (Scalar::Sym(a), Scalar::Sym(b)) => a == b,
            (Scalar::Bool(a), Scalar::Bool(b)) => a == b,
            (Scalar::Nil, Scalar::Nil) => true,
            // Compare floats by raw bits so the type is a true equivalence
            // relation (required for hash-consing determinism).
            (Scalar::Float(a), Scalar::Float(b)) => a.to_bits() == b.to_bits(),
            (Scalar::Range(a), Scalar::Range(b)) => a == b,
            (Scalar::Regexp(a), Scalar::Regexp(b)) => a == b,
            (Scalar::Opaque(a), Scalar::Opaque(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Scalar {}

impl std::hash::Hash for Scalar {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.tag().hash(state);
        match self {
            Scalar::Int(v) => v.hash(state),
            Scalar::BigInt(v) => v.hash(state),
            Scalar::Str(v) => v.hash(state),
            Scalar::BrokenStr(v) => v.hash(state),
            Scalar::Sym(v) => v.hash(state),
            Scalar::Bool(v) => v.hash(state),
            Scalar::Nil => {}
            Scalar::Float(v) => v.to_bits().hash(state),
            Scalar::Range(v) => v.hash(state),
            Scalar::Regexp(v) => v.hash(state),
            Scalar::Opaque(v) => v.hash(state),
        }
    }
}

impl PartialOrd for Scalar {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Scalar {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Scalar::Int(a), Scalar::Int(b)) => a.cmp(b),
            (Scalar::BigInt(a), Scalar::BigInt(b)) => a.cmp(b),
            (Scalar::Str(a), Scalar::Str(b)) => a.cmp(b),
            (Scalar::BrokenStr(a), Scalar::BrokenStr(b)) => a.cmp(b),
            (Scalar::Sym(a), Scalar::Sym(b)) => a.cmp(b),
            (Scalar::Bool(a), Scalar::Bool(b)) => a.cmp(b),
            (Scalar::Nil, Scalar::Nil) => Ordering::Equal,
            (Scalar::Float(a), Scalar::Float(b)) => a.to_bits().cmp(&b.to_bits()),
            (Scalar::Range(a), Scalar::Range(b)) => a.cmp(b),
            (Scalar::Regexp(a), Scalar::Regexp(b)) => a.cmp(b),
            (Scalar::Opaque(a), Scalar::Opaque(b)) => a.cmp(b),
            _ => self.tag().cmp(&other.tag()),
        }
    }
}

/// A key in a hash-shape. Ruby hash literals pin any value-pinned scalar key —
/// the reference's `HashShape::ALLOWED_KEY_CLASSES` (Symbol, String, Integer,
/// Float, true, false, nil). Key identity is Ruby `Hash#eql?`: `1` (an `Int`)
/// and `1.0` (a `Float`) are DISTINCT keys, while `1.0` and `1.00` collide —
/// reproduced here because `Float` is stored by its raw `f64` bits (matching
/// [`Scalar::Float`]'s `to_bits` convention), so the derived `Eq`/`Hash`/`Ord`
/// give the runtime's collision semantics for free.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum ShapeKey {
    Sym(String),
    Str(String),
    /// A String key whose bytes are not valid UTF-8 ([`Scalar::BrokenStr`]):
    /// `{"\xFF" => 1, "\xFE" => 2}` keeps two keys (rigor-rs#280).
    BrokenStr(Vec<u8>),
    Int(i64),
    /// An Integer key outside `i64` (a Ruby Bignum), carried as its signed
    /// decimal spelling (mirroring [`Scalar::BigInt`]): the reference admits
    /// Integer keys of any size (`HashShape::ALLOWED_KEY_CLASSES`). Kept
    /// distinct from `Int` so `i64` values never have two spellings
    /// (rigor-rs#1094).
    BigInt(String),
    /// A float key, stored by raw bits (see the type doc): `1.0` == `1.00`,
    /// distinct from the `Int(1)` key.
    Float(u64),
    /// The `true` / `false` singleton keys.
    Bool(bool),
    /// The `nil` singleton key.
    Nil,
    /// A non-literal / not-yet-modeled key (never built from a hash literal;
    /// retained as the erase/display fallback).
    Other,
}

/// One member of a [`Type::HashShape`]: a key, its value type, and whether the
/// key is *optional* (key-absent).
///
/// CRITICAL (special-types.md / normalization.md): an optional key is NOT the
/// same as a present-`nil` value. Absence is not a stored value, so the
/// `optional` flag MUST NOT be folded into the value type by nil-widening.
#[derive(Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ShapeMember {
    pub key: ShapeKey,
    pub value: TypeId,
    pub optional: bool,
}

/// The interned type carrier set. The full lattice from value-lattice.md.
///
/// `Dynamic(TypeId)` wraps the static facet `T` of a dynamic-origin value
/// (`untyped == Dynamic[top]`). Per ADR note, dynamic *provenance* (which kind
/// of dynamic source) is a SIDE-CHANNEL and deliberately NOT a field here, so it
/// cannot affect structural equality or hashing.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Type {
    /// Greatest static value type (TypeScript `unknown`-like). Distinct from
    /// `untyped`/`Dynamic[top]`.
    Top,
    /// The empty type. `bot <: T` for all `T`.
    Bottom,
    /// Dynamic-origin wrapper around a static facet. `untyped == Dynamic[Top]`.
    /// Provenance is a side-channel, NOT carried here.
    Dynamic(TypeId),
    /// A nominal class applied to type arguments (`Array[Integer]`, ...).
    Nominal { class: ClassId, args: Vec<TypeId> },
    /// The class object itself (`singleton(C)`): the value of the constant `C`,
    /// distinct from `Nominal{C}` which is an instance of `C`.
    Singleton(ClassId),
    /// A value-pinned literal (`Constant[3]`, `Constant["hi"]`, ...).
    Constant(Scalar),
    /// Per-position array shape (`Tuple[Constant[1], Constant["a"]]`).
    Tuple(Vec<TypeId>),
    /// Per-key hash shape. The second field is the extra-key policy: `true`
    /// means OPEN (unlisted keys may exist, as after `Hash#default=`), `false`
    /// closed. Members preserve the optional/present-nil distinction (see
    /// [`ShapeMember`]).
    HashShape(Vec<ShapeMember>, bool),
    /// A bounded integer range. `None` bound means open in that direction.
    IntegerRange { min: Option<i64>, max: Option<i64> },
    /// A bounded float range (`Float[1.0..2.0]`), ADR-109 stage 3.
    FloatRange(FloatRangeScalar),
    /// A base type restricted by a refinement predicate.
    Refined { base: TypeId, refinement: RefinementId },
    /// Set difference `base - removed` (negative fact / complement display).
    Difference { base: TypeId, removed: TypeId },
    /// Intersection of carriers (`A & B & ...`).
    Intersection(Vec<TypeId>),
    /// Complement `~T` of a carrier.
    Complement(TypeId),
    /// Defunctionalised higher-kinded application `App[uri, args...]` (ADR-20).
    App { uri: HktUri, args: Vec<TypeId> },
    /// A `Data.define` instance with named members.
    DataInstance { class: ClassId, members: Vec<(String, TypeId)> },
    /// Result marker: expression whose value should not be used. Not an
    /// ordinary value type (special-types.md).
    Void,
    /// Result marker: the receiver's own type (`self`).
    SelfType,
    /// Result marker: an instance of the surrounding class.
    Instance,
    /// Result marker: the class object itself.
    ClassType,
    /// Union of carriers (`A | B | ...`). Built only through the normalizing
    /// builder; members held in canonical order.
    Union(Vec<TypeId>),
}

impl Type {
    /// Stable discriminant tag, used as the primary key of the total order over
    /// `Type` (canonical union/intersection member ordering). The numeric
    /// values are arbitrary but MUST stay stable for deterministic output.
    pub(crate) fn tag(&self) -> u8 {
        match self {
            Type::Bottom => 0,
            Type::Top => 1,
            Type::Constant(_) => 2,
            Type::IntegerRange { .. } => 3,
            Type::Nominal { .. } => 4,
            Type::Tuple(_) => 5,
            Type::HashShape(_, _) => 6,
            Type::DataInstance { .. } => 7,
            Type::Refined { .. } => 8,
            Type::App { .. } => 9,
            Type::Intersection(_) => 10,
            Type::Difference { .. } => 11,
            Type::Complement(_) => 12,
            Type::Dynamic(_) => 13,
            Type::Union(_) => 14,
            Type::Void => 15,
            Type::SelfType => 16,
            Type::Instance => 17,
            Type::ClassType => 18,
            Type::Singleton(_) => 19,
            Type::FloatRange(_) => 20,
        }
    }
}
