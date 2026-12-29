# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: comment section 3 control, tap block returns.
# Recorded reference/port tuples from the issue:
#   reference UM; head same; base silent

Repo.tap { |q| 1 }.zork
