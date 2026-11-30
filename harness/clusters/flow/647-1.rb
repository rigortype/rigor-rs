# frozen_string_literal: false
# Issue: rigor-rs#647 (https://github.com/rigortype/rigor-rs/issues/647)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   # port: undefined method `zz' for 1
#   # reference: silent (plus unresolved `y`)

x = 1
if x.is_a?(String) && (y || x.zz)
end
# port: undefined method `zz' for 1
# reference: silent (plus unresolved `y`)
