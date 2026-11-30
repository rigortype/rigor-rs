# frozen_string_literal: false
# Issue: rigor-rs#600 (https://github.com/rigortype/rigor-rs/issues/600)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   v0.4.8 ref: silent; port: `for 1`
#   v0.4.8 ref: silent; port: always-truthy-condition

f = [[1]]
g = f
f[0] << 2
g[0][0].zork                    # v0.4.8 ref: silent;  port: `for 1`
if g[0].size == 2 then puts 1 end  # v0.4.8 ref: silent; port: always-truthy-condition
