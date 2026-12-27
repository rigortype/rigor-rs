# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: comment section 3, tap on a project class object whose block raises. Next to finding 7.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM zork for singleton(Repo); base silent

Repo.tap { |q| raise "x" }.zork
