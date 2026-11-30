# frozen_string_literal: false
# Issue: rigor-rs#785 (https://github.com/rigortype/rigor-rs/issues/785)
# Subcluster: F1e
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   ref: exit=1, \`for Hash[Dynamic[top] | Symbol, Dynamic[top] | Integer]\`
#   port: exit=0, silent
#   ref: exit=1, \`for { a: 1 }\`
#   port: exit=0, silent

def m
  h = {a: 1}
  h[:b] = 2
  h
end
x = m
x.frobnicate_zzz
