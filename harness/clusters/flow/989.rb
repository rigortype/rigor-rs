# Issue: rigor-rs#989 (https://github.com/rigortype/rigor-rs/issues/989)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `undefined method 'w' for [[Array[Dynamic[top]]]]`; port: `undefined method 'w' for [[[]]]`
#   reference: `undefined method 'w' for [[Array[Dynamic[top]]]]`

b = [[[]]]; [1].each { |b| [2].each { b[0][0] << 1 } }; b.w
