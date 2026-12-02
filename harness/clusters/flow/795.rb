# Issue: rigor-rs#795 (https://github.com/rigortype/rigor-rs/issues/795)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method@5:3 undefined method 'upcase' for 1`; port: silent
#   reference: `call.undefined-method@5:3 [error] undefined method `upcase' for 1`

y = "s"
x = <<~A
  #{y = 1}
A
y.upcase
