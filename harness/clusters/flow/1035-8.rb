# Issue: rigor-rs#1035 (https://github.com/rigortype/rigor-rs/issues/1035)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference silent; port fires

  c = [1]; begin; d = [c]; d[0].nope; rescue; d[0] << 2; retry; end

