# Issue: rigor-rs#988 (https://github.com/rigortype/rigor-rs/issues/988)
# Subcluster: F1a
# Row provenance: explicit top-level row instantiated from the issue template
# Recorded reference/port tuples from the issue:
#   block-parameter shadow — ref `nope for 3`

x = nil
c = [1]
begin
  [3].each { |c| c.nope }
rescue
  c << 2
  retry
end
