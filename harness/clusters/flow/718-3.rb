# Issue: rigor-rs#718 (https://github.com/rigortype/rigor-rs/issues/718)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: fires the inline `call.undefined-method` tuple; port: silent
#   reference: `call.undefined-method@3:7 undefined method 'frobnicate_b2' for String`
#   reference: `call.undefined-method@10:3 undefined method 'frobnicate_b3' for "s" | 1`
#   reference: `call.undefined-method@4:7 undefined method 'frobnicate_b4' for File::Stat | String`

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
