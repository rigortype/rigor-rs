# Issue: rigor-rs#1050 (https://github.com/rigortype/rigor-rs/issues/1050)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   The reference keeps a write inside a begin with no rescue (or rescue-less ensure-only begin); the port is silent:
#   Both engines are currently silent, but the reference's shape is broader than necessary. Desired work: port the reference's guard reasoning more precisely so an inert/nested guard does not unbind an otherwise precise outer `$!`.

begin
  0
rescue
  -> { $!.is_a?(StandardError) }
  $!.chomp
end
