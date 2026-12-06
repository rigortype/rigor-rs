# Issue: rigor-rs#598 (https://github.com/rigortype/rigor-rs/issues/598)
# Subcluster: F1e
# Row provenance: issue body — the `begin/rescue` arm of the control and
#   exception constructs list.
# Recorded reference/port tuples (measured at this slice's head):
#   reference: silent; port before S11b: `call.possible-nil-receiver`.

s = "ab"
unless s =~ /(x)/
  return
end
begin
  x = 1
rescue
  y = 2
end
k = Regexp.last_match(1)
k.upcase
