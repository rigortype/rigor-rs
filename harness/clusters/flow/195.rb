# frozen_string_literal: false
# Issue: rigor-rs#195 (https://github.com/rigortype/rigor-rs/issues/195)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

c = rand > 0.5
x = (c ? 1 : (c ? true : false))
[x].frob
