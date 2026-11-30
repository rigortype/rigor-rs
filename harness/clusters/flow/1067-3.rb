# frozen_string_literal: false
# Issue: rigor-rs#1067 (https://github.com/rigortype/rigor-rs/issues/1067)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `call.undefined-method@2:5 [error] undefined method `foo' for nil`; port: silent. Also `a.foo` should report `for 1`, and `for a, z in [[1, 2]]; z.foo; end` should report `for 2`. The review notes that `bind_multi_targets` reaches `node_scope_ty`'s nested for-index path but not the body env the call rule reads.

for a, z in [1]
  z.foo
end
