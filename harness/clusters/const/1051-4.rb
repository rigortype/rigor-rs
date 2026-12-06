# Issue: rigor-rs#1051 (https://github.com/rigortype/rigor-rs/issues/1051)
# Subcluster: Ke
# probe-project: 1051-4
# Row provenance: third row of the issue's probe table (cross-file); the project's
#   lib/a.rb carries the write the issue puts in a.rb
# Recorded reference/port tuples from the issue:
#   a.rb M::K = 5 + b.rb x = M::K; x.bogus — reference fires for 5; port silent

x = M::K
x.bogus
