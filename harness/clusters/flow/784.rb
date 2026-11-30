# frozen_string_literal: false
# Issue: rigor-rs#784 (https://github.com/rigortype/rigor-rs/issues/784)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: \`for Array[Dynamic[top] | String]\`
#   port: \`for Array\` (masked today by the port's unparameterized

a = ARGV.dup
a << 1
a.frobnicate_zzz
