# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 lost coverage (comment section 2), define_method break.
# Recorded reference/port tuples from the issue:
#   reference UM zork for Symbol; head silent

Repo.define_method(:a) { |q| break "a" }.zork
