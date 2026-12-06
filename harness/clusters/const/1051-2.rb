# Issue: rigor-rs#1051 (https://github.com/rigortype/rigor-rs/issues/1051)
# Subcluster: Ke
# Row provenance: second row of the issue's probe table
# Recorded reference/port tuples from the issue:
#   module M; K = [1]; end; M::K = 5; M::K.bogus
#     reference fires for 5 | [1]; port silent

module M
  K = [1]
end
M::K = 5
M::K.bogus
