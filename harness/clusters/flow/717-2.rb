# frozen_string_literal: false
# Issue: rigor-rs#717 (https://github.com/rigortype/rigor-rs/issues/717)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method@2:31 undefined method 'frobnicate_a1' for String`
#   port: silent
#   reference: `call.undefined-method@3:7 undefined method 'frobnicate_a2' for String`
#   port: silent

def a2(x)
  if x.is_a?(::String) && true
    x.frobnicate_a2
  end
end
