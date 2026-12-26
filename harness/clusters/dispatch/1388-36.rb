# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: comment section 3, tap block calls exit.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM; base silent

Repo.tap { |q| exit }.zork
