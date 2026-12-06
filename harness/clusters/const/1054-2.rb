# Issue: rigor-rs#1054 (https://github.com/rigortype/rigor-rs/issues/1054)
# Subcluster: Ka
# Row provenance: the issue's FP probe 2 (mutation widening)
# Recorded reference/port tuples from the issue:
#   reference widens Rooted37::TABLE and stays silent; PR #1045 port reports
#     undefined method 'bogus' for nil at the exact hash read

class Rooted37; end
Rooted37::TABLE = { a: 1 }
module Outer37
  class ::Rooted37
    TABLE[:b] = 2
  end
end
Rooted37::TABLE[:b].bogus
