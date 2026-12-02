# Issue: rigor-rs#814 (https://github.com/rigortype/rigor-rs/issues/814)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference-silent, port fires `for "s" | 0 | 1`:

y = gets ? 1 : "s"
x = 0
while y.is_a?(Integer) || y.is_a?(Unresolved); x = y; end
x.zz
