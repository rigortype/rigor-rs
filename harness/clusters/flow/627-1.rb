# Issue: rigor-rs#627 (https://github.com/rigortype/rigor-rs/issues/627)
# Subcluster: F1e
# Row provenance: first fence in issue body; `f = [1]` supplies the reported element and the fence names the `f[0].nope` witness
# Recorded reference/port tuples from the issue:
#   reference silent; port: `nope` for 1

f = [1]
@g = f; @g << 2
f[0].nope
