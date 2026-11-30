# frozen_string_literal: false
# Issue: rigor-rs#569 (https://github.com/rigortype/rigor-rs/issues/569)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   REF: silent (dead — the case raised)
#   REF: for "x" (this case CAN match; code continues)

FOO = "x"
case FOO
in Integer then nil
end
FOO.after1   # REF: silent (dead — the case raised)
case FOO
in String then nil
end
FOO.after2   # REF: for "x" (this case CAN match; code continues)
