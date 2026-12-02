# Issue: rigor-rs#839 (https://github.com/rigortype/rigor-rs/issues/839)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `frob for nil` (literal fold — the call is skipped); port: silent

y = nil&.frozen?; y.frob
