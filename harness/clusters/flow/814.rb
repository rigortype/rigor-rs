# frozen_string_literal: false
# Issue: rigor-rs#814 (https://github.com/rigortype/rigor-rs/issues/814)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

y = gets ? 1 : "s"
x = 0
while y.is_a?(Integer) || y.is_a?(Unresolved); x = y; end
x.zz
