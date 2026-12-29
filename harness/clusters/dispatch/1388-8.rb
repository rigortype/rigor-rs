# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 lost coverage (comment section 2), nilr break as a condition.
# Recorded reference/port tuples from the issue:
#   reference ATC always falsey; head silent

x = Repo.nilr { |r| break }; puts 1 if x
