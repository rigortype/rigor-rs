# Upstream: rigortype/rigor#3783 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3783-B
# probe-project: 3783-ov
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: silent, exit 0
#   50: silent, exit 0
#   51: silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def probe
  Ov.new.num(1) { |v| v.even? }
end
