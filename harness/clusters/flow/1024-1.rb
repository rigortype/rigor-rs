# frozen_string_literal: false
# Issue: rigor-rs#1024 (https://github.com/rigortype/rigor-rs/issues/1024)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: for "s" (RBS Kernel#exit outranks the project singleton)

class String; def self.exit; nil; end; end
x = "b"; if rand > 0; x = "s"; else; x = "t"; String.exit; end; x.w     # ref: for "s"  (RBS Kernel#exit outranks the project singleton)
