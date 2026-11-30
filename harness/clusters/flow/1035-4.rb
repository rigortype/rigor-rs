# Issue: rigor-rs#1035 (https://github.com/rigortype/rigor-rs/issues/1035)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   All are reference-fires / port-silent on the #1033 head:
#   Reference silent / port fires:

   c = [1]; begin; d = c; d += [2]; d.nope; rescue; d << 2; retry; end
   
