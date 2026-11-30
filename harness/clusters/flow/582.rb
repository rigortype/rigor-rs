# frozen_string_literal: false
# Issue: rigor-rs#582 (https://github.com/rigortype/rigor-rs/issues/582)
# Subcluster: F1c
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   (no full tuple stated beside this concrete input; do not infer one here)

class C
  def self.exit!(*) = nil
  def self.m
    begin
      1
    rescue
      q = 1
      exit!
    end
    Float(q).w
  end
end
