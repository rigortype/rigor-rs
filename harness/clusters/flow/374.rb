# Issue: rigor-rs#374 (https://github.com/rigortype/rigor-rs/issues/374)
# Subcluster: F1e
# Row provenance: inline row in issue body; minimal `s = "abc"` receiver binding required by the recorded ternary-source nilability tuple
# Recorded reference/port tuples from the issue:
#   reference fires possible-nil receiver on `upcase`; port silent

s = "abc"
x = c ? s[0] : nil; x.upcase
