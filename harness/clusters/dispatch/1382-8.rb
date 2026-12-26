# Issue: rigor-rs#1382 (https://github.com/rigortype/rigor-rs/issues/1382)
# Subcluster: model
# probe-project: 1382-toarr
# Row provenance: G. The issue adds def self.toarr to G. Unioned element type loses its literals.
# Recorded reference/port tuples from the issue:
#   reference UM for "a" | 1; head Integer | String; base Integer

G.toarr(1, 'a').first.nope
