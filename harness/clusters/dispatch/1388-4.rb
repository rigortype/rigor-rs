# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 cost (comment section 1), W.with_block break 1.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

c = nil; c = 1 if W.with_block { break 1 }; c.succ
