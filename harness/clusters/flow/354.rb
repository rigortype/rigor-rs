# Issue: rigor-rs#354 (https://github.com/rigortype/rigor-rs/issues/354)
# Subcluster: F1e
# Row provenance: inline row in issue body; `bignum` is the issue’s metasyntactic large-integer literal, instantiated here as that literal because the mechanism is `IntegerLit{value: None}`
# Recorded reference/port tuples from the issue:
#   reference fires `frobnicate` for "s" | 1; port silent

h = {99999999999999999999 => 1}
h[99999999999999999999] ||= "s"
h[99999999999999999999].frobnicate
