# frozen_string_literal: false
# Issue: rigor-rs#647 (https://github.com/rigortype/rigor-rs/issues/647)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   # port: undefined method `zz' for nil
#   # reference: silent

foo = nil
if foo&.empty? && foo.zz
end
# port: undefined method `zz' for nil
# reference: silent
