# Issue: rigor-rs#783 (https://github.com/rigortype/rigor-rs/issues/783)
# Subcluster: F1e
# Row provenance: fence row in comment 1
# Recorded reference/port tuples from the issue:
#   The receiver is a ternary-union `String | nil` and the method is a plain (non-mutator) String method, so it is not collection-specific — the minimal shape seems to be "nilable non-collection receiver calling a method NilClass does not answer". `x.sub(1, 2, 3)` and `x.sub(1, "a")" behave the same (ref fires nil-receiver only, port silent).

x = rand > 0.5 ? "s" : nil; x.sub()
