# Issue: rigor-rs#1010 (https://github.com/rigortype/rigor-rs/issues/1010)
# Subcluster: F1a
# Row provenance: bullet row instantiated into the issue’s explicit retry template
# Recorded reference/port tuples from the issue:
#   [9].each { d.nope; d = c } — reference silent, port `nope for [0]`

x = nil
c = [1]
begin
  d = [0]
  [9].each { d.nope; d = c }
rescue
  c << 2
  retry
end
