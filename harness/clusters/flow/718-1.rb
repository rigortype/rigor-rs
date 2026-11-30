# Issue: rigor-rs#718 (https://github.com/rigortype/rigor-rs/issues/718)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: call.undefined-method@2:6 undefined method 'frobnicate_b1' for String; port: silent

def b1(x)
  x&.frobnicate_b1 if x.is_a?(::String)
end
