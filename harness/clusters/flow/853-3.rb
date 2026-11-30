# frozen_string_literal: false
# Issue: rigor-rs#853 (https://github.com/rigortype/rigor-rs/issues/853)
# Subcluster: F1c
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: src | reference | port (master)
#   | `y = "s"; y.upcse unless y` | silent | `undefined method `upcse' for String` |

y = "s"; y.upcse unless y
