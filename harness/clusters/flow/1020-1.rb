# frozen_string_literal: false
# Issue: rigor-rs#1020 (https://github.com/rigortype/rigor-rs/issues/1020)
# Subcluster: F1a
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   @h = {}; begin; raise; rescue => @h[:e]; end; @h.w # reference: silent port: call.undefined-method `w' for {}

@h = {}; begin; raise; rescue => @h[:e]; end; @h.w
# reference: silent    port: call.undefined-method `w' for {}
