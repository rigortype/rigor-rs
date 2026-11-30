# Issue: rigor-rs#781 (https://github.com/rigortype/rigor-rs/issues/781)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   both: `for [1]` (control row)

def m
  c = [1]
  c.nope
end
