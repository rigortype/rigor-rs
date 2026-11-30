# frozen_string_literal: false
# Issue: rigor-rs#999 (https://github.com/rigortype/rigor-rs/issues/999)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent
#   port: `call.undefined-method` `zork for Array` (T and D)

c = [1]; n = nil; begin; c[0] = "s"; n = c; rescue; retry; end; n.zork
