# Issue: rigor-rs#193 (https://github.com/rigortype/rigor-rs/issues/193)
# Subcluster: Ka
# Row provenance: first row of the issue's re-triage table
# Recorded reference/port tuples from the issue:
#   module M; class ::String; def self.hs = 1; end; end; String.hs
#     reference silent; port (master 9d10276) call.undefined-method for singleton(String),
#     re-triage on master 0068ab1 records the row as fixed (silent both)

module M
  class ::String
    def self.hs = 1
  end
end
String.hs
