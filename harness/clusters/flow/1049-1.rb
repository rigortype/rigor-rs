# Issue: rigor-rs#1049 (https://github.com/rigortype/rigor-rs/issues/1049)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: fires `undefined method 'chomp' for nil`; port: silent

$_ = 1
until gets
  $_.chomp
end
