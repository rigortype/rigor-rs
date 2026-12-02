# Issue: rigor-rs#1009 (https://github.com/rigortype/rigor-rs/issues/1009)
# Subcluster: F1a
# Row provenance: bullet row instantiated into the issue’s explicit retry template
# Recorded reference/port tuples from the issue:
#   d = [0]; d = (d = c; d = [2]); d.nope — reference fires on the fresh value, port silent

x = nil
c = [1]
begin
  d = [0]; d = (d = c; d = [2]); d.nope
rescue
  c << 2
  retry
end
