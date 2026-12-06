# Issue: rigor-rs#920 (https://github.com/rigortype/rigor-rs/issues/920)
# Subcluster: Ka
# Row provenance: the issue's probe table
# Recorded reference/port tuples from the issue:
#   module Outer; class ::Rooted; K = 9; end; end + class Rooted; K.bogus
#     reference fires for 9; port silent

module Outer
  class ::Rooted
    K = 9
  end
end
class Rooted
  K.bogus
end
