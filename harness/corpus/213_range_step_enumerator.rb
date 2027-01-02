# rigor-rs#1534 — Range#step / Range#% return the structured
# Enumerator[Dynamic[top], Range] after the v0.5.1 overlay sync, selected
# through the reference OverloadSelector passes; the Enumerator#to_a chain
# keeps its element type and the union index read answers 1 | 2.

x1 = (0..).step(2)
x1.zzz
x2 = (1..10).step
x2.zzz
x3 = (1..10) % 0.5
x3.zzz
x4 = (1..10).step(2).to_a
x4.zzz
h = c ? [1] : [2]
h[(0..).step(2)].zzz
h[(0..1).step(1)].zzz

# Controls: the block-free Range Enumerator answers and `each`/`to_a` stay.
x5 = (1..10).each
x5.zzz
x6 = (1..10).to_a
x6.zzz
x7 = (1..6).each_slice(2)
x7.zzz
x8 = (1..3).each_with_index
x8.zzz
x9 = (1..3).select
x9.zzz
x10 = (1..3).map
x10.zzz

# Controls: explicit step shapes (nonzero, negative, float, nil, string
# range, float range, imprecise/union argument) all answer the Enumerator.
x11 = (0..).step(3)
x11.zzz
x12 = (0..).step(-2)
x12.zzz
x13 = (1..10).step(0.5)
x13.zzz
x14 = (1..10).step(nil)
x14.zzz
x15 = ("a".."e").step
x15.zzz
x16 = ("a".."e").step("a")
x16.zzz
x17 = (1.0..2.0).step(0.5)
x17.zzz
x18 = (1..10) % 2
x18.zzz
x19 = (1..10) % -2
x19.zzz
s = rand(2) == 0 ? 2 : 0.5
x20 = (1..10).step(s)
x20.zzz
x21 = (1..10).step(rand(2) == 0 ? 2 : "a")
x21.zzz
s2 = rand(2) == 0 ? 2 : 3
x22 = (1..6).each_slice(s2)
x22.zzz

# Controls: Enumerator chains from a Range step.
x23 = (1..10).step(2).map
x23.zzz
x24 = (1..10).step(2).each
x24.zzz
x25 = (1..10).step(2).each_slice(2)
x25.zzz
x26 = (1..10).each.to_a
x26.zzz
x27 = [1, 2].each.to_a
x27.zzz
x28 = [1, 2].each_slice(2).to_a
x28.zzz
x29 = (1..10).step(2).first
x29.zzz
