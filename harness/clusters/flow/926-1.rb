# frozen_string_literal: false
# Issue: rigor-rs#926 (https://github.com/rigortype/rigor-rs/issues/926)
# Subcluster: F1c
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: source | reference | port
#   | `x = 1; if true; x = "s"; end; if x; end; x.bogus` | `for "s"` + warn | warn only (x self-read sees `Dynamic[top]`; `y = x` reads `"s"` fine — env is OK, only self-reads after a folded predicate degrade) |

x = 1; if true; x = "s"; end; if x; end; x.bogus
