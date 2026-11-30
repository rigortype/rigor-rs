# Issue: rigor-rs#781 (https://github.com/rigortype/rigor-rs/issues/781)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: `for Array[Dynamic[top]]`; port: `for Array`

def m
  a = [1]
  a.map! { |x| "s" }
  a.nope
end
