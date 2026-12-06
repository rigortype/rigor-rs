# Issue: rigor-rs#919 (https://github.com/rigortype/rigor-rs/issues/919)
# Subcluster: Kb
# Row provenance: the issue's probe table
# Recorded reference/port tuples from the issue:
#   class M::N; Array = [1, 2].sample; end + Array.bogus inside module M; class N
#     reference fires for 1 | 2; port fires for singleton(Array) (same-key message drift)

class M::N
  Array = [1, 2].sample
end
module M
  class N
    Array.bogus
  end
end
