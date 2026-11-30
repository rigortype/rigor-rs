# frozen_string_literal: false
# Issue: rigor-rs#597 (https://github.com/rigortype/rigor-rs/issues/597)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `call.possible-nil-receiver@7:5`. Port after #589: silent (master fired). Also `unless line !~ /(a)/ … else return end` and the one-line `if line =~ /(a)/ then else return end`. Fix direction: in `guard_match_edge`, decline the `then_body.is_empty()` arm or port the reference's guard-shape gate.

if line =~ /(a)/
else
  return
end
k = Regexp.last_match(1)
k.upcase
