# Issue: rigor-rs#197 (https://github.com/rigortype/rigor-rs/issues/197)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `flow.always-truthy-condition` at 1:4 and 4:4 (falsey), 10:5, 11:8 and 14:4 (truthy); while silent.
#   Port: `flow.unreachable-branch` at 2:3, 5:3, 10:16 and 12:3; no diagnostic for `if (1) then`.

if (false)
  1
end
if (nil)
  1
end
while (false)
  1
end
x = (true) ? 1 : 2
unless (1)
  2
end
if (1) then
  3
end
