# Issue: rigor-rs#138 (https://github.com/rigortype/rigor-rs/issues/138)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference at upstream e59b7b89: silent on `counts[:b] + 1`; port: fires `+ for nil` (the older v0.3.9 oracle fired too)
#   e59b7b89: SILENT v0.3.9: undefined method `+' for nil port: fires

counts = { a: 1 }
counts.default = 0
counts[:b] + 1   # e59b7b89: SILENT   v0.3.9: undefined method `+' for nil   port: fires
