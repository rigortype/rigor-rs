# Upstream: rigortype/rigor#3852 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3852-A
# v0.5.1-silent
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@2:29 [error] undefined method `force' for Enumerator[Array[1 | 2], Enumerator::Lazy[Integer]], exit 1
#   50: silent, exit 0
#   51: silent, exit 0
#   port (measured at bc2fe74a): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def lz
  [1, 2].lazy.each_slice(2).force
end
