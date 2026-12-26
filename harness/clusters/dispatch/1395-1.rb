# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: finding 4, tap with an extra argument.
# Recorded reference/port tuples from the issue:
#   reference wrong-arity only; head UM zorkq for singleton(Integer); arity missing

Integer.tap(:a) { |x| x }.zorkq
