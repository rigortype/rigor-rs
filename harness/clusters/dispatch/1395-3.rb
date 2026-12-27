# Issue: rigor-rs#1395 (https://github.com/rigortype/rigor-rs/issues/1395)
# Subcluster: ladder
# Row provenance: finding 5, refine Class. The inline comment is the issue's. The singleton_class alternate has no separate tuple.
# Recorded reference/port tuples from the issue:
#   reference silent; head UM zorkq for String

class Foo; end
module R
  refine Class do          # also: refine Foo.singleton_class do
    def inspect = nil
  end
end
using R
Foo.inspect.zorkq
