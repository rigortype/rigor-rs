# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: comment section 3 control, instance tap whose block raises.
# Recorded reference/port tuples from the issue:
#   reference silent; head silent; base silent

Repo.new.tap { |q| raise "x" }.zork
