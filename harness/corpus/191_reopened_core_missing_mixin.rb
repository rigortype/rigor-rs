# rigor-rs#1336: a project reopen of a core class whose mixin cannot resolve
# fails that class's definition build on the reference (`NoMixinFoundError` /
# `MixinClassError`), so every call into it reads `Dynamic[top]` — the return
# lookup included (`a = "x".shout; a.nope` must stay silent). An `extend` of a
# missing module fails only the singleton build; the instance surface keeps
# answering. Must-still-fire control: an untouched receiver keeps witnessing.

# String's instance build fails: returns, tuples and existence all decline.
a = "x".shout
a.nope
c = "x".pair
c.nope
"x".zork

# Symbol's singleton build fails on `extend`; its instance surface still
# builds (the control below fires through Array#size).
b = Symbol.zing
b.nope
Symbol.zork

[1].size.nope
