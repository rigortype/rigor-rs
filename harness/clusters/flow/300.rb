# Issue: rigor-rs#300 (https://github.com/rigortype/rigor-rs/issues/300)
# Subcluster: F1c
# Row provenance: fence row in issue body; only the syntactically required final `end` is supplied
# Recorded reference/port tuples from the issue:
#   reference silent on the `if a[:k] == 1` predicate; port fires always-truthy

c = true
a = {}; b = {}
(c ? a : b)[:k] = 1
if a[:k] == 1
end
