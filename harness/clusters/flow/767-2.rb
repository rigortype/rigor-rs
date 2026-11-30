# frozen_string_literal: false
# Issue: rigor-rs#767 (https://github.com/rigortype/rigor-rs/issues/767)
# Subcluster: F1g
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   z = (x += 3) # expression-position: ref binds `4` twice — port silent

z = (x += 3)   # expression-position: ref binds `4` twice — port silent
z.zz
