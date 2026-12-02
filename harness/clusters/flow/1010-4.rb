# Issue: rigor-rs#1010 (https://github.com/rigortype/rigor-rs/issues/1010)
# Subcluster: F1a
# Row provenance: fully spelled gvar row in the issue body
# Recorded reference/port tuples from the issue:
#   x = nil; c = [1]; $d = [0]; begin; $d = c; $d.nope; rescue; c << 2; retry; end — reference silent, port `nope for [1]`

x = nil
c = [1]
$d = [0]
begin
  $d = c
  $d.nope
rescue
  c << 2
  retry
end
