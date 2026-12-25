# Upstream #3328 / #3320 (v0.4.9) — a literal key read on a union of shapes
# asks each `Tuple` / `HashShape` member for its own answer first
# (`RbsDispatch.shape_member_read`); a member the shape tier declines keeps
# its `Array[E]` / `Hash[K, V]` projection. Fixtures 179 and 184 hold the
# rows this retracted; these are the per-member answers themselves, and
# every firing row is a must-still-fire control for the retraction.
c = rand > 0.5

# `dig` with one literal key.
h1 = c ? { a: 1 } : { a: 2 }
h1.dig(:a).zzz               # for 1 | 2
h1.dig(:b).zzz               # for nil
g1 = c ? { a: 1 } : [3]
g1.dig(0).zzz                # silent — nil | 3
t1 = c ? [1] : [2, 3]
t1.dig(0).zzz                # for 1 | 2
t1.dig(1).zzz                # silent — nil | 3
t1.dig(5).zzz                # for nil

# `fetch`: a key that can miss raises, so that member keeps the projection.
h2 = c ? { a: 1 } : { a: 2, b: 3 }
h2.fetch(:a).zzz             # for 1 | 2
h2.fetch(:b).zzz             # for 1 | 3
h2.fetch(:zz).zzz            # for 1 | 2 | 3
t2 = c ? [1] : [2, 3]
t2.fetch(0).zzz              # for 1 | 2
t2.fetch(1).zzz              # for 1 | 3
t2.fetch(-1).zzz             # for 1 | 3
k2 = c ? :a : :b
h2[k2].zzz                   # silent — a union key one shape does not declare
h2.fetch(k2).zzz             # for 1 | 2 | 3

# `first` / `last` / `[]` on Tuple members.
t3 = c ? [1] : [2, 3]
t3.first.zzz                 # for 1 | 2
t3.last.zzz                  # for 1 | 3
t3[0].zzz                    # for 1 | 2
t3[-1].zzz                   # for 1 | 3
t3[1].zzz                    # for 1 | 3 — out of range keeps the projection
e3 = c ? [] : [2]
e3.first.zzz                 # silent — nil | 2
e3[0].zzz                    # silent — the empty Tuple's projection is untyped
m3 = c ? [1, "s"] : { a: 2 }
m3[0].zzz                    # silent — 1 | nil
m3[:a].zzz                   # for "s" | 1 | 2
x3 = (c ? { a: 1 } : [1])[0]
x3.zzz                       # silent — nil | 1
puts 1 if x3                 # silent — not always truthy
