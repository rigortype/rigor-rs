# Issue: rigor-rs#330 (https://github.com/rigortype/rigor-rs/issues/330)
# Subcluster: F1f
# Row provenance: inline row in issue body; minimal `v = 1` subject binding required by the recorded `for 1.0` tuple
# Recorded reference/port tuples from the issue:
#   reference fires `w` for 1.0; port silent

v = 1
case v; in a then Float(a).w; end
