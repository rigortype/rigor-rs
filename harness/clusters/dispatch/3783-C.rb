# Upstream: rigortype/rigor#3783 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3783-C
# probe-project: 3783-ov
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@3:26 [error] undefined method `even?' for Symbol, exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): silent, exit 0 (G1); re-measured 2026-12-31: silent, exit 0

def probe
  n = Src.new.numeric
  Ov.new.only(n) { |v| v.even? }
end
