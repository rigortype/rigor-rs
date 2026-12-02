# Issue: rigor-rs#845 (https://github.com/rigortype/rigor-rs/issues/845)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `foo_a for nil` + `foo_b for 1`; port: silent

x = [1, nil].sample
if x.nil?
  x.foo_a
else
  x.foo_b
end
