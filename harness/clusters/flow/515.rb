# frozen_string_literal: false
# Issue: rigor-rs#515 (https://github.com/rigortype/rigor-rs/issues/515)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `x.upcase` fires `undefined-method for nil`, `y.upcase` fires `possible-nil-receiver`
#   port: BOTH fire `possible-nil-receiver`

s = "abc"
s[9] ||= nil
s[0] ||= nil
x = s[9]
y = s[0]
x.upcase
y.upcase
