# Upstream: rigortype/rigor#3746 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3746-B
# probe-project: 3746-k
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@4:20 [error] undefined method `upcase' for Integer, exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): silent, exit 0 (G1); re-measured 2026-12-31: silent, exit 0

def probe
  k = K.new
  u = Src.new.int_or_str
  k.agr(u) { |v| v.upcase }
end
