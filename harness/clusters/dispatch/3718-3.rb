# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3718-3
# probe-project: 3718-sp
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: silent, exit 0
#   50: silent, exit 0
#   51: silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def probe(opts)
  r = Sp.new
  r.id(1, **opts).succ
end
