# Issue: rigor-rs#331 (https://github.com/rigortype/rigor-rs/issues/331)
# Subcluster: F1g
# Row provenance: op-write bullet with the issue’s `"abc"[v].w` witness
# Recorded reference/port tuples from the issue:
#   reference: `w` for "c"; port silent

v = 1; v += 1; "abc"[v].w
