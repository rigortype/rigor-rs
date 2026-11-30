# frozen_string_literal: false
# Issue: rigor-rs#783 (https://github.com/rigortype/rigor-rs/issues/783)
# Subcluster: F1e
# Row provenance: fence row in comment 1
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

x = rand > 0.5 ? "s" : nil; x.sub()
