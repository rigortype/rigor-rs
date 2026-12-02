# Issue: rigor-rs#797 (https://github.com/rigortype/rigor-rs/issues/797)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `flow.always-truthy-condition@1:4` and no arm diagnostic; port: `call.undefined-method@3:5 undefined method 'upcase' for 1`
#   reference: `flow.always-truthy-condition@1:4 [warning] condition is always falsey …` and nothing else (the arm is dead)

if 1 == "s"
  y = 1
  y.upcase
end
