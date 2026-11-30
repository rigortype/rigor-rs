# frozen_string_literal: false
# Issue: rigor-rs#353 (https://github.com/rigortype/rigor-rs/issues/353)
# Subcluster: F1e
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   ref fires `frobnicate` for `"s" | 1`; port silent

@h[:a] ||= "s"; @h[:a].frobnicate
