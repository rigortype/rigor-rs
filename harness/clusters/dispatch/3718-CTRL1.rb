# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: CTRL-1
# probe-project: 3718-sp
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@3:12 [error] undefined method `upcase' for Integer, exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): fires, exit 1; re-measured 2026-12-31: SILENT, exit 0 (delta vs survey source-read; G2)

def probe
  r = Sp.new
  r.two(1).upcase
end
