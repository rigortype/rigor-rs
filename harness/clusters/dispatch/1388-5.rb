# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1, same cause, different diagnostic (nilr break).
# Recorded reference/port tuples from the issue:
#   reference and base UM succ for nil plus ATC; head PNR

x = Repo.nilr { |r| break }; y = nil; y = 1 if x; y.succ
