# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 cost (comment section 1), unless x.nil?.
# Recorded reference/port tuples from the issue:
#   reference silent; head PNR; base silent

x = Repo.open { |r| break r }; y = nil; y = 1 unless x.nil?; y.succ
