# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 cost (comment section 1), break r used as a condition.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = Repo.open { |r| break r }; y = x ? 1 : nil; y.succ
