# frozen_string_literal: false
# Issue: rigor-rs#1050 (https://github.com/rigortype/rigor-rs/issues/1050)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: fires `chomp` for `2`
#   port: silent

begin
  $@ = [2]
end
$@.first.chomp
