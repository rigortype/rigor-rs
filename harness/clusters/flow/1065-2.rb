# Issue: rigor-rs#1065 (https://github.com/rigortype/rigor-rs/issues/1065)
# Subcluster: F1b
# Row provenance: issue table’s `for x in COLL` template; added `x.w` to witness the recorded element
# Recorded reference/port tuples from the issue:
#   reference element 1; port silent

for x in [1].select { break }.each
  x.w
end
