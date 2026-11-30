# frozen_string_literal: false
# Issue: rigor-rs#783 (https://github.com/rigortype/rigor-rs/issues/783)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: exit=1 (fires on the nilable receiver)
#   port: exit=0, silent

def f(h, c)
  h = nil if c
  h.merge!(k: 9)
  h.frobnicate_zzz
end
