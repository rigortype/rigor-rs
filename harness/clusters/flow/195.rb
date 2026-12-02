# Issue: rigor-rs#195 (https://github.com/rigortype/rigor-rs/issues/195)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `undefined-method@3:5 … for [1 \| false]` + `always-truthy-condition@2:15` (always falsey)
#   port: `undefined-method@3:5 … for [bool \| 1]` (message drift) and no flow warning

c = rand > 0.5
x = (c ? 1 : (c ? true : false))
[x].frob
