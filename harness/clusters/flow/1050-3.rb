# frozen_string_literal: false
# Issue: rigor-rs#1050 (https://github.com/rigortype/rigor-rs/issues/1050)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

begin
  0
rescue
  -> { $!.is_a?(StandardError) }
  $!.chomp
end
