# Upstream: rigortype/rigor#3852 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3852-D
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: silent, exit 0
#   50: silent, exit 0
#   51: silent, exit 0
#   port: silent, exit 0; re-measured 2026-12-31: silent, exit 0

def lz4
  [1, 2].lazy.with_index { |x, i| x }.force
end
