# frozen_string_literal: false
# Issue: rigor-rs#521 (https://github.com/rigortype/rigor-rs/issues/521)
# Subcluster: F1a
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: silent (`c` at `c.nope` joins `[1] | Dynamic[top]` ≈ `Dynamic`). Port: `undefined method 'nope' for Array` on the #520 branch (master fired `for [1]` — both FPs).

def m(x)
  c = [1]
  begin
    c.nope
  rescue
    c = x
    retry
  end
end
