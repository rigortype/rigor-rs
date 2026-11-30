# Issue: rigor-rs#847 (https://github.com/rigortype/rigor-rs/issues/847)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent on `foo_a`; `foo_b for nil`; port: adds `foo_b` where reference is silent

x = nil; until x&.nil?; x.foo_a; end; x.foo_b
