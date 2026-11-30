# frozen_string_literal: false
# Issue: rigor-rs#718 (https://github.com/rigortype/rigor-rs/issues/718)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method@2:6 undefined method 'frobnicate_b1' for String`
#   reference: `call.undefined-method@3:7 undefined method 'frobnicate_b2' for String`
#   reference: `call.undefined-method@10:3 undefined method 'frobnicate_b3' for "s" | 1`
#   reference: `call.undefined-method@4:7 undefined method 'frobnicate_b4' for File::Stat | S

def b2(x)
  while x.is_a?(::String)
    x.frobnicate_b2
  end
end
