# frozen_string_literal: false
# Issue: rigor-rs#841 (https://github.com/rigortype/rigor-rs/issues/841)
# Subcluster: F1b
# Row provenance: indented row in comment 1
# Recorded reference/port tuples from the issue:
#   reference: `frob for "s"`; port: silent. `until (x).nil?` is parity (`frob for "s"`) only because the paren decline keeps the carrier — the unparen'd `until` exit still diverges.

x = "s"
until x.nil?
  break
end
x.frob
