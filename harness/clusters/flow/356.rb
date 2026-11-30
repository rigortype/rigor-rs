# frozen_string_literal: false
# Issue: rigor-rs#356 (https://github.com/rigortype/rigor-rs/issues/356)
# Subcluster: F1b
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for Float master(before #351): for Float after #351: SILENT

v = STDIN.gets
case v
when (q = 1; Integer) then 1
else 2
end while v == "x"
Float(q).w
# ref: for Float   master(before #351): for Float   after #351: SILENT
