# frozen_string_literal: false
# Issue: rigor-rs#1067 (https://github.com/rigortype/rigor-rs/issues/1067)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `call.undefined-method@2:3 [error] undefined method `foo' for nil`; port: silent.
#   Reference: `undefined method `foo' for 1`; port: silent. Same family: `a, z = ARGV` (reference `for String

a, z = 1..2
z.foo
