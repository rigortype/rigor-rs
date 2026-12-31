# rigor-rs#863 — the element reads besides `[]` on verbatim-carrier unions.
# The reference's `dispatch_union` erases each member to `Array[E]` /
# `Hash[K,V]` and unions the RBS answers, so `fetch` / `first` / `last` /
# `at` / `slice` / `sample` / `min` / `max` read the same element envelope
# `h[k]` does (fixture 179).

# Array-only reads: every member a Tuple / Array.
a1 = c ? [1] : [2, 3]
a1.first.zzz                 # for 1 | 2 — v0.4.9 (#3328): each Tuple reads its own end
a1.last.zzz                  # for 1 | 3 — v0.4.9 (#3328)
a1.at(0).zzz                 # for 1 | 2 | 3
a1.sample.zzz                # for 1 | 2 | 3
a1.min.zzz                   # for 1 | 2 | 3
a1.max.zzz                   # for 1 | 2 | 3
a1.slice(0).zzz              # for 1 | 2 | 3
a1.slice("x").zzz            # for 1 | 2 | 3 — `(int)` fallback, as `[]`

# `at` has one overload: any argument answers the element.
a2 = c ? [1] : [2]
a2.at(0..1).zzz              # for 1 | 2
a2.at(eval("0")).zzz         # for 1 | 2

# `fetch` answers the element / value on both kinds, for any key; the
# two-argument form joins the default.
a3 = c ? [1] : [2, 3]
a3.fetch(5).zzz              # for 1 | 2 | 3
a3.fetch(0..1).zzz           # for 1 | 2 | 3
a3.fetch(0, 9).zzz           # for 1 | 2 | 3 | 9

h4 = c ? { a: 1 } : { b: 2 }
h4.fetch(:zz).zzz            # for 1 | 2
h4.fetch(:a, "d").zzz        # for "d" | 1 | 2

h5 = c ? { a: 1 } : [1]
h5.fetch(0).zzz              # for 1
h5.fetch(0, 2).zzz           # for 1 | 2

# The answer flows through locals, chains and `&.`.
a6 = c ? [[1]] : [[2]]
a6.first.first.zzz           # for 1 | 2
x6 = (c ? [1, "s"] : [2]).last
x6.zzz                       # for "s" | 2 — v0.4.9 (#3328)
a2&.first.zzz                # for 1 | 2 — nil-free receiver, plain dispatch

a7 = c ? [1] : ARGV
a7.first.zzz                 # for 1 | String — Array nominal member

# A non-scalar-literal hash key still contributes the generic Hash member's
# value arm, and a scalar non-verbatim member dispatches its own RBS `[]`.
r13 = c ? { (0..1) => 1 } : { b: 2 }
r13[0..1].zzz                # silent — v0.4.9: { b: 2 } reads 2 | nil for a key it cannot hold
u14 = c ? [1] : 2
u14[0].zzz                   # for 1 | Integer

# `ARGV[0]` types String, so it does not select Array's Range overload.
a15 = c ? [1] : [2]
a15[ARGV[0]].zzz             # for 1 | 2

# rigor-rs#863 residuals: a nominal Integer member, an Integer-only union
# bit-fold, block forms, and the optional `random:` keyword.
m14 = c ? [1] : ARGV.size
m14[0].zzz                   # for 1 | Integer

b15 = c ? 1 : 2
b15[0].zzz                   # for 0 | 1 — reference ConstantFolding bit fold
b15[1].zzz                   # for 0 | 1

a16 = c ? [1] : [2, 3]
a16.first { |x| x }.zzz      # for 1 | 2 | 3 — ShapeDispatch declines a block
a16.last { }.zzz             # for 1 | 2 | 3
a16.at(0) { }.zzz            # for 1 | 2 | 3
a16.min { }.zzz              # for 1 | 2 | 3
a16.fetch(0) { 9 }.zzz       # for 1 | 2 | 3 | 9 — block overload joins T
a16.fetch(0, 9) { 8 }.zzz    # for 1 | 2 | 3 | 9 — 2-arg overload ignores block
a16.sample(random: Random.new(1)).zzz # for 1 | 2 | 3

h16 = c ? { a: 1 } : { b: 2 }
h16.fetch(:z) { 9 }.zzz      # for 1 | 2 | 9
h16.fetch(:z) { |k| k }.zzz  # silent both sides — block param untyped

# --- declines ----------------------------------------------------------------

# The count / pair / slice forms answer arrays, not the element.
a8 = c ? [1] : [2, 3]
a8.first(1).zzz              # silent both sides
a8.min(2).zzz                # silent both sides
a8.slice(0, 1).zzz           # silent both sides
a8.slice(0..1).zzz           # silent both sides — Range overload, as `[]`
a8.dig(0).zzz                # for 1 | 2 — v0.4.9 (#3328): each Tuple answers its own slot
a8.fetch(*ARGV).zzz          # silent both sides — splat hides the arity
a8.fetch(0, nil).zzz         # silent both sides — nil joins

# Array-only reads decline when any member is a Hash.
h9 = c ? { a: 1 } : [1]
h9.first.zzz                 # silent both sides — Hash#first is a pair
h10 = c ? { a: 1 } : { b: 2 }
h10.min.zzz                  # silent both sides
h10.at(0).zzz                # silent both sides — undefined on Hash

# A truly imprecise index, and one typed as a Range, still decline the read.
a15[eval("0")].zzz          # silent both sides — imprecise argument
a15[0..1].zzz                # silent both sides — Range overload

# A non-answering or empty member declines the whole read.
a11 = c ? [1] : "s"
a11.first.zzz                # silent both sides
a12 = c ? [] : [2]
a12.first.zzz                # silent both sides — untyped joins
