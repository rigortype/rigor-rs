# rigor-rs#130 (ADR-109 stage 1): a call whose one argument is a Range
# LITERAL, read through the literal's endpoints.
#
# The reference types the literal `Constant[1..6]` and three precise folds read
# it: `Kernel#rand` / `Random.rand` (`RandomFolding`) land in the range, and
# `clamp` on a bare Integer / Float (#861) lands in the bracket. The port
# answers the same `Integer[a..b]` carrier (its `IntegerRange`); a Float range
# carrier it does not have, so every `Float[a..b]` answer is a recorded gap.

# --- 1. `rand` over an Integer literal range: FIRES on both engines ---------
rand(1..6).frobnicate_r1
rand(1...6).frobnicate_r3
rand(-3..-1).frobnicate_r4
rand(1..1).frobnicate_r5
Kernel.rand(1..6).frobnicate_r9
Random.rand(1..6).frobnicate_r10
# A pinned local endpoint is a static endpoint too.
hi = 3
rand(1..hi).frobnicate_r13
# Control: the scalar overload still answers Integer.
rand(5).frobnicate_r14

# --- 2. `rand` the fold declines: SILENT on both engines --------------------
# An open end, an empty range or a non-finite end falls to the nilable
# `(::Range[T]) -> T?` overload; a String range to the `Integer?` envelope.
rand(1..).frobnicate_s1
rand(..6).frobnicate_s2
rand(5..1).frobnicate_s3
rand(1...1).frobnicate_s4
rand(1.0...1.0).frobnicate_s5
rand(1.0..Float::INFINITY).frobnicate_s6
rand("a".."z").frobnicate_s7
def s8(x) = rand(1..x).frobnicate_s8
def s9(x) = rand(x..6).frobnicate_s9

# --- 3. `clamp(range)` on a bare Integer / Float: FIRES on both engines -----
n = Integer.sqrt(50)
n.clamp(1..9).frobnicate_c1
n.clamp(1..).frobnicate_c2
n.clamp(..9).frobnicate_c3
n.clamp(-5..-1).frobnicate_c4
# The fold declines an exclusive end and a reversed bracket; the RBS
# `(Range[A]) -> (self | A)` it falls back to still joins to Integer.
n.clamp(1...9).frobnicate_c5
n.clamp(9..1).frobnicate_c6
# A one-point bracket folds to the constant.
n.clamp(4..4).frobnicate_c10
f = rand
f.clamp(1.0...2.0).frobnicate_c11

# --- 4. SILENT on both engines ----------------------------------------------
# An untyped receiver has no class to fold on.
def c9(m) = m.clamp(1..9).frobnicate_c9
# Control: a method the class defines.
n.clamp(1..9).succ
# A bounded result joined with a literal (`3 | Integer[1..6]`) is a union no
# negative rule witnesses on; a bare `Integer` there would collapse and fire.
j1 = rand(1..6)
j1 = 3 if n > 1
j1.frobnicate_j1
j2 = rand(1..6) || 3
j2.frobnicate_j2
j3 = rand(1..5)
j3 ||= 2
j3.frobnicate_j3
j4 = n.clamp(1..9)
j4 = 3 if n > 1
j4.frobnicate_j4
j5 = rand(1.0..2.0)
j5 = 3.0 if n > 1
j5.frobnicate_j5
j6 = rand(1..6)
j6 = rand(10..12) if n > 1
j6.frobnicate_j6

# --- 5. Recorded gaps (reference only) --------------------------------------
# A Float range carrier (`Float[1.0..2.0]`): the port declines rather than
# answer a bare `Float` that a join would collapse (row j5).
rand(1.0..2.0).frobnicate_r2
rand(1.0..1.0).frobnicate_r6
rand(1..2.0).frobnicate_r7
rand(1.0..2).frobnicate_r8
Random.rand(1.0..2.0).frobnicate_r11
Random.rand(1.0..2).frobnicate_r12
f.clamp(1.0..2.0).frobnicate_c7
f.clamp(1.0..Float::INFINITY).frobnicate_c8
# `Random.new.rand(...)`: `Random` instances have no RBS dispatch in the port
# (only the CORE_CLASSES table does).
Random.new.rand(1.0..2.0).frobnicate_g1
# An `is_a?`-guarded parameter does not type a chained call in a def body.
def g2(m)
  return unless m.is_a?(Integer)
  m.clamp(1..9).frobnicate_g2
end
# A Bignum endpoint: the port's Bignum scalar declines the fold.
rand(2**70..2**71).frobnicate_g3
# A mixed bracket is `Float | Integer` upstream, which still witnesses; the
# port declines it.
n.clamp(1.0..9.0).frobnicate_g5
f.clamp(1..9).frobnicate_g6
# An untyped end: the reference reads `Range[Integer]` off the typed end.
def g7(m) = Integer.sqrt(m).clamp(1..m).frobnicate_g7
# A value-pinned receiver folds to the constant (`5`) upstream; the port
# leaves a Constant receiver to its own fold tier.
5.clamp(1..9).frobnicate_g4
