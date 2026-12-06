# Issue: rigor-rs#791 (https://github.com/rigortype/rigor-rs/issues/791)
# Subcluster: Kc
# Row provenance: the issue's inside-a-class-body row
# Recorded reference/port tuples from the issue:
#   class Q; begin; rescue A; rescue A; end; end — reference silent;
#     port fires flow.shadowed-rescue-clause@1:27

class Q
  begin; rescue A; rescue A; end
end
