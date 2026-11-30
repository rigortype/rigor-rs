# frozen_string_literal: false
# Issue: rigor-rs#826 (https://github.com/rigortype/rigor-rs/issues/826)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference silent; port call.undefined-method@5:5 'for Integer'

x = 2 ** 13607      # also: x = 1 << 13607   (Widened Integer)
if x
  1
else
  x.w               # reference silent; port call.undefined-method@5:5 'for Integer'
end
