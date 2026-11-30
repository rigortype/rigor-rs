# Issue: rigor-rs#735 (https://github.com/rigortype/rigor-rs/issues/735)
# Subcluster: F1d
# Row provenance: table row instantiated into the issue's explicit `x = 1 << 13606` / `v = x.to_s` template
# Recorded reference/port tuples from the issue:
#   reference fires `zzz` for decimal-int-string; port silent

x = 1 << 13606
v = x.to_s
v.zzz if v
