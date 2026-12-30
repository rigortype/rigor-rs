# Upstream: rigortype/rigor#3783 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3783-A
# probe-project: 3783-ov
# v0.5.1-silent
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@3:25 [error] undefined method `even?' for Symbol, exit 1
#   50: silent, exit 0
#   51: silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def probe
  n = Src.new.numeric
  Ov.new.num(n) { |v| v.even? }
end
