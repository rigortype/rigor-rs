# frozen_string_literal: false
# Issue: rigor-rs#821 (https://github.com/rigortype/rigor-rs/issues/821)
# Subcluster: F1c
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

case x
when Integer then return
else x.foo_b
end
x.foo_after
