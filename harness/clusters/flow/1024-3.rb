# frozen_string_literal: false
# Issue: rigor-rs#1024 (https://github.com/rigortype/rigor-rs/issues/1024)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   x = "b"; if rand > 0; x = "s"; else; x = "t"; String.raise; end; x.w # ref: for "s" (alias raise fail → Kernel#fail, bot)

x = "b"; if rand > 0; x = "s"; else; x = "t"; String.raise; end; x.w    # ref: for "s"  (alias raise fail → Kernel#fail, bot)
