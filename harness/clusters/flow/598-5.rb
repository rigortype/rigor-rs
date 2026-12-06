# Issue: rigor-rs#598 (https://github.com/rigortype/rigor-rs/issues/598)
# Subcluster: F1e
# Row provenance: issue body — "literals and callable forms (… defined? …)".
# Recorded reference/port tuples (measured at this slice's head):
#   reference: silent; port before S11b: `call.possible-nil-receiver`.

s = "ab"
unless s =~ /(x)/
  return
end
z = defined?(s)
k = Regexp.last_match(1)
k.upcase
