# frozen_string_literal: false
# Issue: rigor-rs#1035 (https://github.com/rigortype/rigor-rs/issues/1035)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

   c = [1]; while x; begin; d = c; d.nope; rescue; d << 2; retry; end; end
   
