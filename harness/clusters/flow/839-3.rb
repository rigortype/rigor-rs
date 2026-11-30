# Issue: rigor-rs#839 (https://github.com/rigortype/rigor-rs/issues/839)
# Subcluster: F1d
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `frob for nil` (literal fold wins over dispatch); port: `frob for true`

x = nil; y = nil&.nil?; y.frob
