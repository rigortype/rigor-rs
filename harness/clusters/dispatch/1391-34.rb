# Issue: rigor-rs#1391 (https://github.com/rigortype/rigor-rs/issues/1391)
# Subcluster: selection
# probe-project: 1391-w-no
# Row provenance: comment A, related shape where no overload fits. Belongs to finding 3.
# Recorded reference/port tuples from the issue:
#   reference argument-type-mismatch; head UM plus ATC; base silent

x = W.no(1.0..2.0) ? "s" : 1; x.upcase
