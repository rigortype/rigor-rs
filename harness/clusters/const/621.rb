# Issue: rigor-rs#621 (https://github.com/rigortype/rigor-rs/issues/621)
# Subcluster: Kc
# probe-project: 621
# Row provenance: the issue's lib/b.rb (the row file replaces the project's a.rb;
#   the project's lib/a.rb and sig/ carry the sibling files the issue spells out)
# Recorded reference/port tuples from the issue:
#   Rooted.new.shadow inside module App — reference silent; port (v0.4.8)
#   lib/b.rb:7:26 call.undefined-method for Rooted (resolves top-level ::Rooted)

class Rooted
  def b; File.write("x", "y"); end
end
module App
  class Svc
    def run; ::Rooted.new.a; end
    def run2; Rooted.new.shadow; end
  end
end
