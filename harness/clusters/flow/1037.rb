# frozen_string_literal: false
# Issue: rigor-rs#1037 (https://github.com/rigortype/rigor-rs/issues/1037)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   reference: `call.undefined-method` `undefined method 'upcase' for 1` @1:82 — the rescue-modifier expression types `bot`, so the rescue arm terminates and the folded arm's writes drop.
#   port: silent.

x = 1; if true; x = "s"; begin; raise; rescue; (raise rescue raise); end; end; x.upcase
