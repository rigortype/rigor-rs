# rigor-rs#130 (ADR-109 stage 2, scalar-pair half): `clamp(min, max)` on a
# bare Integer receiver returns inside the bracket whatever the receiver's
# value is. The reference's #861 `fold_unbounded_clamp_pair` answers
# `Integer[min..max]`; the port carries the same `IntegerRange`.

# --- 1. FIRES on both engines ------------------------------------------------
Integer.sqrt(50).clamp(1, 9).frobnicate_p1
Integer.sqrt(50).clamp(-3, -1).frobnicate_p2
# A one-point bracket folds to the constant.
Integer.sqrt(50).clamp(1, 1).frobnicate_p3
# A reversed bracket declines the fold; the RBS `self | Integer` answer still
# erases to Integer for dispatch.
Integer.sqrt(50).clamp(9, 1).frobnicate_p4
# A pinned local endpoint is a static endpoint too.
lo = 1
Integer.sqrt(50).clamp(lo, 9).frobnicate_p5
# A pinned local receiver keeps the bracket, and ordinary Integer methods still
# resolve on it (`digits` answers Array, on which the typo witnesses).
n = Integer.sqrt(50)
n.clamp(1, 9).frobnicate_p6
n.clamp(1, 9).digits.frobnicate_p7

# --- 2. SILENT on both engines ----------------------------------------------
# An unpinned endpoint is not a static bracket.
def s1(x) = Integer.sqrt(50).clamp(1, x).frobnicate_s1
def s2(x) = Integer.sqrt(50).clamp(x, 9).frobnicate_s2
# The two-scalar form has no nil one-sided spelling.
Integer.sqrt(50).clamp(nil, 9).frobnicate_s3
# Control: a method Integer defines stays silent.
n.clamp(1, 9).succ
# The bounded carrier is load-bearing under a join. `3` is already inside the
# bracket, and another bounded Integer draw overlaps it; answering bare
# Integer here would fire where the reference is silent.
def s4(c)
  j = Integer.sqrt(50).clamp(1, 9)
  j = 3 if c
  j.frobnicate_s4
end
def s5(c)
  j = Integer.sqrt(50).clamp(1, 9)
  j = rand(10..12) if c
  j.frobnicate_s5
end

# --- 3. Recorded gaps (reference only) --------------------------------------
# A mixed bracket's answer contains Floats as well as the Integer receiver.
Integer.sqrt(50).clamp(1.0, 9.0).frobnicate_g1
# A Float bracket needs the missing Float range carrier.
rand.clamp(1.0, 2.0).frobnicate_g2
rand.clamp(2.0, 1.0).frobnicate_g3
# Bignum endpoints do not fit the port's i64-backed IntegerRange.
Integer.sqrt(50).clamp(2**70, 2**71).frobnicate_g4
# A value-pinned receiver folds to the clamped constant upstream.
5.clamp(1, 9).frobnicate_g5
# The `is_a?` guard does not type a chained call in a def body (F1).
def g6(x)
  return unless x.is_a?(Integer)
  x.clamp(1, 9).frobnicate_g6
end
# A heterogeneous join (`3.0 | Integer[1..9]`) still witnesses upstream; the
# port's union dispatch declines it.
def g7(c)
  j = Integer.sqrt(50).clamp(1, 9)
  j = 3.0 if c
  j.frobnicate_g7
end
