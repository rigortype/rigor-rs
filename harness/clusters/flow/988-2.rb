# Issue: rigor-rs#988 (https://github.com/rigortype/rigor-rs/issues/988)
# Subcluster: F1a
# Row provenance: explicit top-level row instantiated from the issue template
# Recorded reference/port tuples from the issue:
#   narrowed is_a read — ref `nope for [1]`

x = nil
c = [1]
begin
  if c.is_a?(Array)
    c.nope
  end
rescue
  c = "s"
  retry
end
