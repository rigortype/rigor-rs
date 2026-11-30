# Issue: rigor-rs#796 (https://github.com/rigortype/rigor-rs/issues/796)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `flow.always-truthy-condition@2:11`; port: silent
#   reference: `flow.always-truthy-condition@2:11 [warning] condition is always truthy (the surrounding flow proves it folds to a constant)`

y = "s"
x = "#{if y == 's' then y.upcase end}"
y = 1
