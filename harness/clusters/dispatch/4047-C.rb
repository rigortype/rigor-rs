# Upstream: rigortype/rigor#4047 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 4047-C
# v0.5.1-silent
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@3:27 [error] undefined method `nan?' for Integer, exit 1
#   50: fires same tuple
#   51: silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def rs3(n)
  ri = 1..n
  (ri % 0.5).each { |v| v.nan? }
end
