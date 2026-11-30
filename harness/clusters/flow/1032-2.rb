# Issue: rigor-rs#1032 (https://github.com/rigortype/rigor-rs/issues/1032)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method` `nope` for nil; port: silent

h = {}
h[:a] ||= "s"
begin
  raise
rescue
  nil
ensure
  h = {}
end
h[:a].nope
