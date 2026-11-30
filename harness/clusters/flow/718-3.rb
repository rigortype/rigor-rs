# Issue: rigor-rs#718 (https://github.com/rigortype/rigor-rs/issues/718)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: call.undefined-method@10:3 undefined method 'frobnicate_b3' for "s" | 1; port: silent

module URI
  class HTTP
  end
end

def b3(x)
  y = 1
  while x.instance_of?(::URI::HTTP)
    y = "s"
  end
  y.frobnicate_b3
end
