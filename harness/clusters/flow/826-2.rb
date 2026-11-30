# frozen_string_literal: false
# Issue: rigor-rs#826 (https://github.com/rigortype/rigor-rs/issues/826)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Widened Rational — same row fires 'for Rational' on the port

x = 2 ** -20000     # Widened Rational — same row fires 'for Rational' on the port
if x
  1
else
  x.w
end
