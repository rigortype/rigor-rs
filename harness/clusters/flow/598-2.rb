# Issue: rigor-rs#598 (https://github.com/rigortype/rigor-rs/issues/598)
# Subcluster: F1e
# Row provenance: issue body — "control/exception constructs (while,
#   begin/rescue, rescue modifier, return … if o)".
# Recorded reference/port tuples (measured at this slice's head):
#   reference: silent; port before S11b: `call.possible-nil-receiver`.

s = "ab"
unless s =~ /(x)/
  return
end
while s
  s = s
end
k = Regexp.last_match(1)
k.upcase
