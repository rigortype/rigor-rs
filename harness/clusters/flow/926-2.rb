# frozen_string_literal: false
# Issue: rigor-rs#926 (https://github.com/rigortype/rigor-rs/issues/926)
# Subcluster: F1c
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source | reference | port
#   | `x = 1; x = "s" if RUBY_VERSION < "3.4"; if x; x.bogus; end` | `for 1` + warn | warn only |

x = 1; x = "s" if RUBY_VERSION < "3.4"; if x; x.bogus; end
