# Issue: rigor-rs#1032 (https://github.com/rigortype/rigor-rs/issues/1032)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.possible-nil-receiver` `[]` is undefined on NilClass; port: silent

h = {}
h[:a] ||= "s"
if rand > 0
  h = {} rescue nil
end
h[:a].nope
