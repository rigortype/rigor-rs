# Issue: rigor-rs#1053 (https://github.com/rigortype/rigor-rs/issues/1053)
# Subcluster: Kb
# Row provenance: the issue's probe
# Recorded reference/port tuples from the issue:
#   module N::A; K = 5; end + N::A::K.bogus
#     reference fires undefined method 'bogus' for 5; port silent

module N::A
  K = 5
end
N::A::K.bogus
