# Upstream #3328 / rigor-rs#1411 — multi-key `dig` chains on shape carriers.
# The reference recurses through every literal key (`tuple_dig` / `hash_dig` /
# `chain_dig`) for a lone shape and for each member of a union of shapes.
# Firing rows are must-still-fire controls for the shape tiers; silent rows are
# the declines (non-Integer Tuple key, union step mid-chain, non-shape member).
c = rand > 0.5

# Lone Tuple chains (`tuple_dig`).
t1 = [1, "a"]
t1.dig(1).zork                # for "a"
t1.dig(0).zork                # for 1
t1.dig(5).zork                # for nil — out of range short-circuits to nil
t1.dig(-1).zork               # for "a"
t1.dig(-3).zork               # for nil
t1.dig(1).upcase              # silent — String#upcase
n1 = [[1]]
n1.dig(0, 0).zork             # for 1 — nested Tuple recursion
n2 = [{ a: "s" }]
n2.dig(0, :a).zork            # for "s" — Tuple into HashShape
tn = [nil, "a"]
tn.dig(0, 1).zork             # for nil — Constant[nil] short-circuit
[1, 2].dig(0).zork            # for 1 — literal receiver
t1.dig(:a).zork               # silent — non-Integer Tuple key declines
i1 = c ? 0 : 1
t1.dig(i1).zork               # silent — union key declines on Tuple
t1.dig(1, 0).zork             # silent — non-shape intermediate declines

# Lone HashShape chains (`hash_dig`), including a union key and a Tuple step.
h1 = { a: { b: "s" }, c: 1 }
h1.dig(:a, :b).zork           # for "s"
h1.dig(:a, :z).zork           # for nil — missing key mid-chain
h1.dig(:z, :a).zork           # for nil — missing first key short-circuits
h1.dig(:c, :b).zork           # silent — non-shape intermediate declines
h1.dig(:a, :b, :c).zork       # silent — extra key past a scalar declines
hk = c ? :a : :c
h1.dig(hk).zork               # for 1 | { b: "s" } — union key folds both steps
h1.dig(hk, :b).zork           # silent — chain through a union step declines
h2 = { a: [1] }
h2.dig(:a, 0).zork            # for 1 — HashShape into Tuple

# Union of shapes: every member answers the whole chain (`shape_member_read`).
u1 = c ? { a: { b: "s" } } : { a: { b: 1 } }
u1.dig(:a, :b).zork           # for "s" | 1
u1.dig(:a, :z).zork           # for nil — missing last key in both members
u1.dig(:a, :b).upcase         # silent — union member dispatch
u2 = c ? { a: { b: { d: "s" } } } : { a: { b: { d: 2 } } }
u2.dig(:a, :b, :d).zork       # for "s" | 2 — deep chain
u3 = c ? [[1, "s"]] : [[2]]
u3.dig(0, 1).zork             # silent — "s" | nil
u3.dig(0, 1).upcase           # silent — possible-nil union
u4 = c ? { a: { b: "s" } } : [[1]]
u4.dig(0, 1).zork             # for nil — both members answer nil
u5 = c ? { a: { b: "s" } } : "str"
u5.dig(:a, :b).zork           # silent — a non-shape member declines
u6 = c ? { a: { b: "s" } } : { a: 1 }
u6.dig(:a, :b).zork           # silent — non-shape intermediate declines

# Must-still-fire controls on the ordinary read paths.
h1[:a].zork                   # for { b: "s" }
t1[1].zork                    # for "a"
t1.first.zork                 # for 1
h1.dig(:a).zork               # for { b: "s" }
u7 = c ? { a: 1 } : { a: 2 }
u7.dig(:a).zork               # for 1 | 2 — one-key union dig control
