# Issue: rigor-rs#988 (https://github.com/rigortype/rigor-rs/issues/988)
# Subcluster: F1a
# Row provenance: explicit top-level row instantiated from the issue template
# Recorded reference/port tuples from the issue:
#   retry join append — ref `nope for "a" | String`

x = nil
s = "a"
begin
  s.nope
rescue
  s << "b"
  retry
end
