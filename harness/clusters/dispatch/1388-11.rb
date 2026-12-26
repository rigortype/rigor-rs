# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-repo
# Row provenance: finding 1 lost coverage and finding 10 first bullet, open break "a".
# Recorded reference/port tuples from the issue:
#   reference UM nope for "a" | Repo; head silent (comment) / for Repo (finding 10 at filing)

x = Repo.open { break "a" }; x.nope
