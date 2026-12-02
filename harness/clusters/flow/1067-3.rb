# Issue: rigor-rs#1067 (https://github.com/rigortype/rigor-rs/issues/1067)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: call.undefined-method@2:5 undefined method `foo' for nil; port: silent

for a, z in [1]
  z.foo
end
