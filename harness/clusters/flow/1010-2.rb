# Issue: rigor-rs#1010 (https://github.com/rigortype/rigor-rs/issues/1010)
# Subcluster: F1a
# Row provenance: bullet row instantiated into the issue’s explicit retry template
# Recorded reference/port tuples from the issue:
#   (d = c) && d.nope — reference silent, port `nope for [1]`

x = nil
c = [1]
begin
  d = [0]
  (d = c) && d.nope
rescue
  c << 2
  retry
end
