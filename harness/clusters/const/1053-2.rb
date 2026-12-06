# Issue: rigor-rs#1053 (https://github.com/rigortype/rigor-rs/issues/1053)
# Subcluster: Kb
# Row provenance: the round-2 review row in the issue comments (same-file compact header)
# Recorded reference/port tuples from the issue:
#   reference fires for 5 at all three reads; PR #1045 port fires inside module Admin15
#     and at top-level Holder::K but is silent at Admin15::Holder::K

class Admin15::Holder::Inner; end
module Admin15
  Holder::K = 5
  Holder::K.bogus
end
Admin15::Holder::K.bogus
Holder::K.bogus
