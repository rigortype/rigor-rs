# Issue: rigor-rs#988 (https://github.com/rigortype/rigor-rs/issues/988)
# Subcluster: F1a
# Row provenance: explicit top-level row instantiated from the issue template
# Recorded reference/port tuples from the issue:
#   multi-assignment kill — ref `nope for [2]`

x = nil
c = [1]
begin
  c, e = [2], 1
  c.nope
rescue
  c << 2
  retry
end
