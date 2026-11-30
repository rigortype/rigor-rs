# Issue: rigor-rs#1068 (https://github.com/rigortype/rigor-rs/issues/1068)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: call.undefined-method@4:5 undefined method `foo' for 1; call.undefined-method@6:5 undefined method `foo' for nil; flow.always-truthy-condition@3:4
#   port: call.undefined-method@6:5 undefined method `foo' for nil; flow.always-truthy-condition@3:4

h = {}
h[:a], z = 1
if z == 1
  1.foo
else
  z.foo
end
