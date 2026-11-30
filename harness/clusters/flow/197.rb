# frozen_string_literal: false
# Issue: rigor-rs#197 (https://github.com/rigortype/rigor-rs/issues/197)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Port: `flow.unreachable-branch` at the branch arm instead — @2:3, @5:3, @10:16, @12:3 — and nothing for `if (1) then`. Without the parens both engines agree (`if false` → `flow.unreachable-branch` @2:3 on both; `while false` silent on both), so the divergence is specifically the parenthesized-literal combination: the reference types the parens group (a `StatementsNode` tai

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
