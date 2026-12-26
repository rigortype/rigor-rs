# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 lost coverage (comment section 2), each_row break.
# Recorded reference/port tuples from the issue:
#   reference UM upcase for Integer; head silent

x = Repo.each_row { |r| break r }; x.upcase
