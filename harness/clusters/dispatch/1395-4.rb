# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: finding 5, inspect used as a condition. The / in the issue is a line break so y.succ is the next line.
# Recorded reference/port tuples from the issue:
#   reference PNR; head silent

class Foo; end
module R
  refine Class do          # also: refine Foo.singleton_class do
    def inspect = nil
  end
end
using R
y = Foo.inspect ? 1 : nil
y.succ
