# frozen_string_literal: false
# Issue: rigor-rs#718 (https://github.com/rigortype/rigor-rs/issues/718)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method@10:3 undefined method 'frobnicate_b3' for "s" | 1`
#   reference: `call.undefined-method@4:7 undefined method 'frobnicate_b4' for File::Stat | String`

def b4(x)
  z = nil
  if x.is_a?(::String) || x.is_a?(::File::Stat)
    x.frobnicate_b4
  end
end
