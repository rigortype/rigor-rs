# frozen_string_literal: false
# Issue: rigor-rs#311 (https://github.com/rigortype/rigor-rs/issues/311)
# Subcluster: F1g
# Row provenance: fence row in comment 1
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

v = []
rand > 0.5 && puts(<<~T
  #{v.push(1)}
T
)
v.frobnicate
