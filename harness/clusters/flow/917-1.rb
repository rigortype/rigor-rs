# frozen_string_literal: false
# Issue: rigor-rs#917 (https://github.com/rigortype/rigor-rs/issues/917)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: silent (union "s" | 1) — port: for "s" (FP)

@x = "s"
y = (case v when (@x = 1; Integer) then 1 end) rescue nil
@x.bit_length    # ref: silent (union "s" | 1) — port: for "s" (FP)
