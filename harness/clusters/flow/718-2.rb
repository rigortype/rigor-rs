# Issue: rigor-rs#718 (https://github.com/rigortype/rigor-rs/issues/718)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: call.undefined-method@3:7 undefined method 'frobnicate_b2' for String; port: silent

def b2(x)
  while x.is_a?(::String)
    x.frobnicate_b2
  end
end
