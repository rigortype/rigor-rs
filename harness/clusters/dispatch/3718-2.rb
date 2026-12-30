# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3718-2
# probe-project: 3718-sp
# v0.5.1-silent
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@3:20 [error] undefined method `even?' for String, exit 1
#   50: silent, exit 0
#   51: silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def probe(opts)
  r = Sp.new
  r.two(1, **opts).even?
end
