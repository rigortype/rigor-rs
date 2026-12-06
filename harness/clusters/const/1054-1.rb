# Issue: rigor-rs#1054 (https://github.com/rigortype/rigor-rs/issues/1054)
# Subcluster: Ka
# Row provenance: the issue's FP probe 1 (path-write key)
# Recorded reference/port tuples from the issue:
#   reference fires only inside the rooted body and at Rooted23::X::K.bogus;
#     PR #1045 port also files the write under Outer23::X::K and fires there,
#     and the equality row can feed flow.always-truthy-condition; master is silent

module Outer23
  module X; end
  class ::Rooted23
    module X; end
    X::K = 1
    X::K.bogus
  end
end
Outer23::X::K.bogus
Rooted23::X::K.bogus
puts 1 if Outer23::X::K == 1
