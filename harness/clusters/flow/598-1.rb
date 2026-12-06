# Issue: rigor-rs#598 (https://github.com/rigortype/rigor-rs/issues/598)
# Subcluster: F1e
# Row provenance: issue body — "assignments and compound writes (@x = …,
#   x ||= …, x += …, multi-assign)" among the statements the reference
#   retains the match state through where the port forgot it.
# Recorded reference/port tuples (measured at this slice's head):
#   reference: silent; port before S11b: `call.possible-nil-receiver` on the
#   `k.upcase` (the legacy record/forget layer dropped `$~` at the write).

s = "ab"
unless s =~ /(x)/
  return
end
@iv = 1
k = Regexp.last_match(1)
k.upcase
