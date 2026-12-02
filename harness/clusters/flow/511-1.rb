# Issue: rigor-rs#511 (https://github.com/rigortype/rigor-rs/issues/511)
# Subcluster: F1f
# Row provenance: inline row in issue body; minimal `h` slot setup required by the recorded "s" | 1 tuple
# Recorded reference/port tuples from the issue:
#   reference fires `frobnicate` for "s" | 1; port silent

h = {a: 1}
h[:a] ||= "s"
[{}].each { |x| while c; [{}].each { |h| h[:a] = 9 }; break; end }; h[:a].frobnicate
