# rigor-rs#770 — the `recv[k]` read and the `h[k] ||= v` stored-slot record
# on verbatim-carrier unions. A union whose every member is a Hash/Array
# carrier (Tuple, HashShape) erases each member to `Hash[K,V]` / `Array[E]`
# and unions the `[]` answers (the reference's `dispatch_union` +
# `hash_shape_type_args` / `tuple_type_args`), so `h[k]` reads the element
# envelope — and `verbatim_slot?` admits the union for the `||=` record,
# whose `current` half is the same `[]` read.

# The issue rows: `h[k] ||= v` on an all-verbatim union records
# `narrow_truthy(h[k]) | v`, and a plain `h[k]` reads the envelope.
h1 = c ? { a: 1 } : [1]
h1[0] ||= 5
h1[0].zzz                    # for 1 | 5

h2 = c ? [1] : [2]
h2[0] ||= 5
h2[0].zzz                    # for 1 | 2 | 5

h3 = c ? { a: 1 } : { b: 2 }
h3[0] ||= 5
h3[0].zzz                    # for 5 — v0.4.9: neither closed shape declares 0, so `current` is nil

x4 = (c ? { a: 1 } : [1])[0]
x4.zzz                       # silent — v0.4.9 reads nil | 1 (the shape member answers nil itself)

h5 = c ? [1] : [2, 3]
x5 = h5[1]
x5.zzz                       # for 1 | 3 — v0.4.9: [2, 3][1] is its slot; [1][1] keeps the projection

h6 = c ? { a: 1 } : { a: 2, b: 3 }
x6 = h6[:a]
x6.zzz                       # for 1 | 2 — v0.4.9: each shape reads its own :a

# A non-literal index reads the same envelope.
h7 = c ? { a: 1 } : [1]
i7 = c ? 0 : 1
h7[i7].zzz                   # silent — v0.4.9: a closed shape reads every value plus nil for 0 | 1

# --- declines ----------------------------------------------------------------

# A union with any non-verbatim member declines the whole read.
h8 = c ? [1] : "s"
h8[0].zzz                    # silent both sides

# A negative Integer key on an Array member aliases a non-negative slot —
# `verbatim_slot?` declines, so `||=` records nothing.
h9 = c ? [1] : [2]
h9[-1] ||= 5
h9[-1].zzz                   # silent both sides

# With a Tuple/Array member in the union, the argument selects the `[]`
# overload upstream: a Range or an unresolved argument takes the
# `(Range) -> Array[Elem]?` slice overload, which the envelope arm does
# not model — the read declines whole. (PR #859 review rows.)
args = c ? ["a", "b"] : ["c"]
puts args[1..].join(",")     # silent both sides

h12 = c ? [1] : [2]
h12[0..1].zzz                # silent both sides

r13 = 0..1
h13 = c ? [1] : [2]
h13[r13].zzz                 # silent both sides

h14 = c ? { a: 1 } : [1]
h14[0..1].zzz                # silent both sides

h15 = c ? [1] : [2]
h15[c ? 0 : (0..1)].zzz      # silent both sides

i16 = eval("0")
h16 = c ? [1] : [2]
h16[i16].zzz                 # silent both sides

# Hash-only unions have a single `Hash#[]` overload — the argument does
# not select anything, so even a Range or unresolved key answers the
# value envelope.
g17 = c ? { a: 1 } : { b: 2 }
g17[eval("0")].zzz            # for 1 | 2

g18 = c ? { a: 1 } : { b: 2 }
g18[0..1].zzz                # silent — v0.4.9: a non-key Constant reads every value plus nil

# Non-Range concrete keys hit the `(int)` fallback on both engines.
h19 = c ? [1] : [2]
h19["x"].zzz                 # for 1 | 2

h20 = c ? [1] : [2]
h20[[0]].zzz                 # for 1 | 2

# Controls: the single-carrier rows keep their existing answers.
h10 = { a: 1 }
h10[:a] ||= 2
h10[:a].zzz                  # for 1 | 2

h11 = [1]
h11[0] ||= 5
h11[0].zzz                   # for 1 | 5
