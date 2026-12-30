# Upstream: rigortype/rigor#4047 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 4047-E
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: silent, exit 0
#   50: silent, exit 0
#   51: silent, exit 0
#   port: silent, exit 0; re-measured 2026-12-31: silent, exit 0

def rs5
  (1..3).step(0.5) { |v| v.nan? }
end
