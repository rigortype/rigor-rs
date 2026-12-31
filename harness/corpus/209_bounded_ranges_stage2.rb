# rigor-rs#130 (ADR-109 stage 2/3): value-pinned clamp receivers, chained
# clamps on bounded receivers, the Float range carrier, and `Random#rand`
# instance overload selection.
#
# Parity is (rule, line, column). IntegerRange messages keep the port's
# existing `int<lo, hi>` rendering where the reference prints `Integer[lo..hi]`
# (message drift only, rigor-rs#130 stage 1 note); FloatRange messages render
# the reference's `Float[lo..hi]` spelling.

# --- 1. FIRES on both engines ------------------------------------------------
# Value-pinned receivers fold through the scalar clamp fold.
5.clamp(1, 9).frobnicate_v1
5.clamp(1..9).frobnicate_v2
(5 + 3).clamp(1, 9).frobnicate_v3
5.clamp(1, 9).digits.frobnicate_v4
5.clamp(6, 9).frobnicate_v6
5.0.clamp(1.0, 9.0).frobnicate_v8
5.clamp(1.0, 9.0).frobnicate_v9
5.clamp(1, 9.0).frobnicate_v12
5.clamp(nil, 9).frobnicate_v11
# A reversed pair or an exclusive/reversed range reaches the RBS fallback.
5.clamp(9, 1).frobnicate_v7
5.clamp(1...9).frobnicate_v14
5.clamp(9..1).frobnicate_v15

# Chained clamps intersect the existing IntegerRange carrier.
Integer.sqrt(50).clamp(1, 9).clamp(2, 5).frobnicate_c1
n = Integer.sqrt(50)
n.clamp(1, 9).clamp(2, 5).frobnicate_c2
n.clamp(1..9).clamp(2, 5).frobnicate_c5
n.clamp(1, 9).clamp(2..5).frobnicate_c6
n.clamp(1, 9).clamp(1, 9).frobnicate_c9
n.clamp(1..9).clamp(2..5).frobnicate_c13
n.clamp(1..9).clamp(2, 5).frobnicate_c14
# One-point intersection collapses to the constant.
n.clamp(1, 9).clamp(5, 5).frobnicate_c10
# Reversed / empty intersections answer the RBS union or bare class.
n.clamp(1, 9).clamp(9, 1).frobnicate_c7
n.clamp(1..9).clamp(9..1).frobnicate_c8
n.clamp(1, 9).clamp(10, 20).frobnicate_c11
n.clamp(1..9).clamp(4...6).frobnicate_x10
# A bounded receiver from rand keeps its own bracket on a range clamp.
rand(1..6).clamp(1..9).frobnicate_c4
m = rand(1..6)
m.clamp(1..9).frobnicate_c3
# Mixed brackets reach the RBS union fallback.
n.clamp(1.0, 9.0).frobnicate_x4
n.clamp(1.0..9.0).frobnicate_x5

# Float range carrier from rand over literal ranges.
rand(1.0..2.0).frobnicate_f1
rand(1.0...2.0).frobnicate_f16
rand(0.0...1.0).frobnicate_f17
rand(-1.0..1.0).frobnicate_f18
rand(1..2.0).frobnicate_f6
rand(1.0..2).frobnicate_f7
rand(1.0..1.0).frobnicate_x11
Random.rand(1.0..2.0).frobnicate_f8
Random.rand(1.0..2).frobnicate_f9

# Float clamp brackets on a bare Float receiver.
f = rand
f.clamp(1.0, 2.0).frobnicate_f2
f.clamp(1.0..2.0).frobnicate_f4
f.clamp(1.0..).frobnicate_f12
f.clamp(..2.0).frobnicate_f13
f.clamp(1.0..Float::INFINITY).frobnicate_f15
f.clamp(1.0, 2.0).abs.frobnicate_f19
f.clamp(1.0, 2.0).succ
rand(1.0..2.0).succ
# Reversed / mixed / NaN pair and range brackets reach the RBS fallback.
f.clamp(2.0, 1.0).frobnicate_f9b
f.clamp(1, 2).frobnicate_f10
f.clamp(1..2).frobnicate_f11
f.clamp(1.0, Float::NAN).frobnicate_f14
f.clamp(1.0..Float::NAN).frobnicate_x1
f.clamp(2.0, 2.0).frobnicate_x14

# FloatRange receiver clamps intersect the carrier.
rand(1.0..2.0).clamp(1.0, 2.0).frobnicate_f3
rand(1.0..2.0).clamp(1.5, 3.0).frobnicate_f20
rand(1.0..2.0).clamp(0.0..1.5).frobnicate_f21
rand(1.0..2.0).clamp(1.0, 2.0).frobnicate_f22
rand(1.0..2.0).clamp(1.0..2.0).frobnicate_x12
rand(1.0..2.0).clamp(5.0, 6.0).frobnicate_x2
rand(1.0..2.0).clamp(5.0..6.0).frobnicate_x3

# Random#rand instance dispatch selects the RBS overload by argument shape.
Random.new.rand(1.0..2.0).frobnicate_d1
Random.new.rand(1..6).frobnicate_d2
Random.new.rand(5).frobnicate_d3
Random.new.rand(0.0...1.0).frobnicate_d7
Random.new.rand(1.0).frobnicate_d8
Random.new.rand.frobnicate_d9
Random.new(1).rand(1..6).frobnicate_d10

# A bounded Float comparison still witnesses at the same key (the port keeps
# the pre-narrowing Float[1.0..2.0] message; narrowing is deferred).
x = rand(1.0..2.0)
x > 1.5 ? x.frobnicate_f1 : nil

# --- 2. SILENT on both engines ----------------------------------------------
# Controls: methods the receiver class defines stay silent.
5.clamp(1, 9).succ
5.clamp(1..9).succ
n.clamp(1, 9).succ
n.clamp(1, 9).clamp(2, 5).succ
f.clamp(1.0..2.0).nan?
# A join with a Float literal or another bounded draw stays a union and is
# silent; answering bare Float would collapse and fire.
def j1(c)
  j = rand(1.0..2.0)
  j = 3.0 if c
  j.frobnicate_j1
end
def j2(c)
  j = rand(1.0..2.0)
  j = rand(3.0..4.0) if c
  j.frobnicate_j2
end
# Unpinned bounds and nil one-sided pairs stay silent like the reference.
def s1(x) = Integer.sqrt(50).clamp(1, x).frobnicate_s1
Integer.sqrt(50).clamp(nil, 9).frobnicate_s3
n.clamp(1..9).clamp(nil, 5).frobnicate_s4
f.clamp(nil, 2.0).frobnicate_s5
# An untyped Random receiver is not this fold's.
def d11(r) = r.rand(1..6).frobnicate_d11

# --- 3. Recorded gaps (reference only) --------------------------------------
# F1: an `is_a?` guard does not type a chained call in a def body (#1074).
def g_f1(x)
  return unless x.is_a?(Integer)
  x.clamp(1, 9).frobnicate_g_f1
end
# Union dispatch: the port does not dispatch through a union receiver.
ENV.fetch('X', 30).to_i.clamp(0, 60).seconds.frobnicate_g_union1
def g_union2(c)
  x = c ? Integer.sqrt(5) : 5
  x.clamp(1, 9).frobnicate_g_union2
end
def g_union3(c)
  s = c ? "12" : 3
  s.to_i.clamp(0, 60).seconds.frobnicate_g_union3
end
