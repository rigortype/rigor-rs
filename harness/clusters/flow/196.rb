# Issue: rigor-rs#196 (https://github.com/rigortype/rigor-rs/issues/196)
# Subcluster: F1f
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: only `undefined method 'upcase' for 1` at line 9; port: fires both `+ for nil` at line 8 and `upcase for 1` at line 9
#   Port: fires `+ for nil` at 8:7 AND `upcase for 1` at 9:7. The def-scope filter keeps the in-`def` mutation in the def's own scope (the lexically correct reading), so the outer `h` stays a closed `{ a: 1 }` a

h = { a: 1 }
[1].each do
  def m
    h = { b: 1 }
    -> { h.default = 0 }
  end
end
h[:z] + 1
h[:a].upcase
