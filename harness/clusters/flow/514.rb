# frozen_string_literal: false
# Issue: rigor-rs#514 (https://github.com/rigortype/rigor-rs/issues/514)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent
#   port: `call.possible-nil-receiver@4:3`

s = "abc"
s[9] ||= s[0]
x = s[9]
x.upcase
