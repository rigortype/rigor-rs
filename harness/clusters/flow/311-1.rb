# frozen_string_literal: false
# Issue: rigor-rs#311 (https://github.com/rigortype/rigor-rs/issues/311)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

b = [1, 2, 3]
puts(<<~EOS, b.first.upcase)
  #{b.unshift("s")}
EOS
