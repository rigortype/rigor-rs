# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3718-7
# probe-project: 3718-sp
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@3:17 [error] undefined method `noise' for Float, exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): silent, exit 0 (G2); re-measured 2026-12-31: silent, exit 0

def probe
  r = Sp.new
  r.kw(1, k: 2).noise
end
