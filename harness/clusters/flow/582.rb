# Issue: rigor-rs#582 (https://github.com/rigortype/rigor-rs/issues/582)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference/master: fires `undefined method 'w' for Float`
#   port PR head `c27e101`: silent

class C
  def self.exit!(*) = nil
  def self.m
    begin
      1
    rescue
      q = 1
      exit!
    end
    Float(q).w
  end
end
