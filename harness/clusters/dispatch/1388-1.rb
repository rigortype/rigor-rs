# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 cost (comment section 1), break used as a guard.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR on succ; base silent

x = Repo.open { |r| break r if r.size > 1 }; y = nil; y = 1 if x; y.succ
