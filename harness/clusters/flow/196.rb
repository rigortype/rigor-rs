# Issue: rigor-rs#196 (https://github.com/rigortype/rigor-rs/issues/196)
# Subcluster: F1f
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `call.undefined-method` (`upcase` for 1) at 9:7 only.
#   Port: `+` for nil at 8:7 and `upcase` for 1 at 9:7.

h = { a: 1 }
[1].each do
  def m
    h = { b: 1 }
    -> { h.default = 0 }
  end
end
h[:z] + 1
h[:a].upcase
