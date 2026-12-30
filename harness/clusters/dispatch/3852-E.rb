# Upstream: rigortype/rigor#3852 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3852-E
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@2:29 [error] undefined method `force' for Enumerator[Array[1 | 2], Enumerator[Integer, Array[Integer]]], exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): silent, exit 0 (G1-adjacent); re-measured 2026-12-31: silent, exit 0

def lz5
  [1, 2].each.each_slice(2).force
end
