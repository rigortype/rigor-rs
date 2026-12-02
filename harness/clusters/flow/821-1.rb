# Issue: rigor-rs#821 (https://github.com/rigortype/rigor-rs/issues/821)
# Subcluster: F1c
# Row provenance: indented row in issue body
# Recorded reference/port tuples from the issue:
#   reference: silent on `foo_a` (and silent on the `else` in the while variant); port: fires
#   reference: silent on `foo_a` (and in the `while` variant, silent on the `else`)

x = 1
until false
  case x
  when String then x.foo_a
  else x.foo_b
  end
end
