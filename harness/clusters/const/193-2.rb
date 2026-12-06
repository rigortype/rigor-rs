# Issue: rigor-rs#193 (https://github.com/rigortype/rigor-rs/issues/193)
# Subcluster: Ka
# Row provenance: second row of the issue's re-triage table (class << self control)
# Recorded reference/port tuples from the issue:
#   class ::Object; class << self; def ohs = 1; end; end; Object.ohs
#     reference silent; port silent (fixed before the re-triage)

class ::Object
  class << self
    def ohs = 1
  end
end
Object.ohs
