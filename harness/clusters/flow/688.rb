# frozen_string_literal: false
# Issue: rigor-rs#688 (https://github.com/rigortype/rigor-rs/issues/688)
# Subcluster: F1f
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   oracle: call.undefined-method 'zz' for 1 ; port: silent
#   oracle: call.undefined-method 'zz' for "abc" ; port: silent

def f
  w = 1
  w.zz        # oracle: call.undefined-method 'zz' for 1 ; port: silent
  s = "abc"
  s.zz        # oracle: call.undefined-method 'zz' for "abc" ; port: silent
end
