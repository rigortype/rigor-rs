# frozen_string_literal: false
# Issue: rigor-rs#1070 (https://github.com/rigortype/rigor-rs/issues/1070)
# Subcluster: F1a
# Row provenance: table row in issue body
# Recorded reference/port tuples from the issue:
#   columns: input | reference | port (pr head and master)
#   | `x = 1; def g(a); /(?<a>b)/ =~ "b"; a; end; begin; raise; rescue; x = "e"; g(raise); end; x.upcase` | silent | `undefined method 'upcase' for 1` (**FP**) |

x = 1; def g(a); /(?<a>b)/ =~ "b"; a; end; begin; raise; rescue; x = "e"; g(raise); end; x.upcase
