# Issue: rigor-rs#1382 (https://github.com/rigortype/rigor-rs/issues/1382)
# Subcluster: model
# probe-project: 1382-pk
# Row provenance: comment from PR #1386 round 1. class G wraps the spelled method; the call is G.pk.
# Recorded reference/port tuples from the issue:
#   reference UM for 1 | 2.5; port UM for Float | Integer

G.pk(1, 2.5).nope
