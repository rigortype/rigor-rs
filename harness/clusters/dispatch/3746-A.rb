# Upstream: rigortype/rigor#3746 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3746-A
# probe-project: 3746-k
# v0.5.1-silent
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@4:20 [error] undefined method `upcase' for Integer, exit 1
#   50: silent, exit 0
#   51: silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def probe
  k = K.new
  u = Src.new.int_or_str
  k.blk(u) { |v| v.upcase }
end
