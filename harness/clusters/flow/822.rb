# frozen_string_literal: false
# Issue: rigor-rs#822 (https://github.com/rigortype/rigor-rs/issues/822)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference silent; port fires foo_b

return unless x.is_a?(Integer); case x; when Integer; else x.foo_b; end
