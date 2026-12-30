# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3718-4
# probe-project: 3718-sp
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@4:20 [error] undefined method `even?' for String, exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): silent, exit 0 (G2); re-measured 2026-12-31: silent, exit 0

def probe
  r = Sp.new
  full = { a: 1 }
  r.two(1, **full).even?
end
