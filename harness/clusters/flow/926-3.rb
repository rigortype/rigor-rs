# frozen_string_literal: false
# Issue: rigor-rs#926 (https://github.com/rigortype/rigor-rs/issues/926)
# Subcluster: F1c
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source | reference | port
#   | `if RUBY_VERSION < "3.4"; a = 1; else; x = "s"; end; if x; 1; end` | `flow.always-truthy-condition` | silent (live else-carrier writes widen rather than bind in the snapshot env) |

if RUBY_VERSION < "3.4"; a = 1; else; x = "s"; end; if x; 1; end
