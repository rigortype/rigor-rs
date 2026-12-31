# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3718-8
# probe-project: 3718-sp
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49: call.undefined-method@4:21 [error] undefined method `noise' for :int, exit 1
#   50: call.undefined-method@4:21 [error] undefined method `noise' for :int | :str, exit 1
#   51: same as 50 (upstream #2379 distribution)
#   port (survey source-read): silent, exit 0 (G2); re-measured 2026-12-31: silent, exit 0

def probe(opts)
  r = Sp.new
  u = opts ? 1 : "s"
  r.only(u, **opts).noise
end
