# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 lost coverage (comment section 2), open break r.
# Recorded reference/port tuples from the issue:
#   reference UM zork for Repo; head silent

x = Repo.open { |r| break r }; x.zork
