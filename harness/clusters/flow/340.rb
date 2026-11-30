# Issue: rigor-rs#340 (https://github.com/rigortype/rigor-rs/issues/340)
# Subcluster: F1e
# Row provenance: inline row in issue body
# Recorded reference/port tuples from the issue:
#   reference element-folds the block param and fires `w` for "b"; port silent

[1].each { |x| "abc"[x].w }
