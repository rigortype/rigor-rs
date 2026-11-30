# Issue: rigor-rs#595 (https://github.com/rigortype/rigor-rs/issues/595)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference fires `frobnicate` from the outer-scope case condition; port silent

h = {a: 1}; h[:a] ||= "s"
case h
when h[:a].frobnicate
  1
end
