# Upstream: rigortype/rigor#3718 (Phase 2.11 dispatch retraction; rigor-rs#1486)
# Row: 3718-1
# v0.5.1-silent
# Recorded three-way tuples (survey-phase211.md, 2026-12-30):
#   49 (v0.4.9 pin): call.undefined-method@2:32 [error] undefined method `nan?' for Integer, exit 1
#   50 (v0.5.0): silent, exit 0
#   51 (v0.5.1): silent, exit 0
#   port (survey source-read): silent, exit 0; re-measured 2026-12-31: silent, exit 0

def ds(opts)
  [1, 2].each.sum(0.0, **opts).nan?
end
