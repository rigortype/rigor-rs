# Issue: rigor-rs#839 (https://github.com/rigortype/rigor-rs/issues/839)
# Subcluster: F1d
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `frob for bool` (`nil.frozen?` dispatches to the bool nominal); port: silent

x = nil; y = x&.frozen?; y.frob
