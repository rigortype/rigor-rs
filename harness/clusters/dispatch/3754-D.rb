# Upstream: rigortype/rigor#3754 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3754-D
# probe-project: 3754-k
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@5:21 [error] undefined method `fetch' for Integer, exit 1
#   50: fires same tuple
#   51: fires same tuple
#   port (survey source-read): silent, exit 0 (G1); re-measured 2026-12-31: silent, exit 0

class KOpt
  def each = yield(k: "x")
end
k = KOpt.new
k.each { |a, k2:| a.fetch(:k) }
