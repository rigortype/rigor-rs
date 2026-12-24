# rigor-rs#1333: return lookups for core receivers route through the qualified
# registry, so a namespaced same-leaf twin (AppK::Kernel, AppS::String,
# AppO::Object, AppC::Comparable) cannot leak its return, nil bit, tuple,
# block, block-free, void or arity into a core receiver through the merged
# short-key chain. Every row was measured on the pinned reference v0.4.8; the
# trailing rows are must-still-fire controls.

# Minimal repro: nilable core receiver (`ENV["H"]` is String?). The twin's
# Integer return used to type `c` and fire the chained typo; reference silent.
w = ENV["H"]
c = w.zork
c.nope

# Non-nilable receiver: reference fires only the undefined `zork` on `1`.
a = 1.zork
a.nope

# Nilable return from the twin used to leak `possible-nil-receiver`.
w = ENV["H"]
c = w.zork_nil
c.upcase

# Twin return used to leak `wrong-arity` on the chained call.
w = ENV["H"]
c = w.zork
c.clamp

# Tuple shape leak.
a = 1.zork_tuple
a.nope

# Block-overload return leak.
a = 1.zork_block { |x| x }
a.nope

# Block-free return leak.
a = 1.zork_bf("x")
a.nope

# Namespaced same-leaf String twin leaks only into the short String leaf.
a = "x".zork_str
a.nope

# Namespaced Object / Comparable twins leak through Object/Comparable.
a = 1.zork_obj
a.nope

a = 1.zork_cmp
a.nope

# Twin arity must not leak either.
a = 1.zork_arity(1)
a

# Controls: real core returns still type and fire the chained typo.
"abc".upcase.nope
1.to_s.nope
[1].map { |x| x }.nope

# Control: the namespaced class's own return still types its receiver.
AppCtl::Str.new.zork_s.nope
