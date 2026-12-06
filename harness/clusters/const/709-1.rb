# Issue: rigor-rs#709 (https://github.com/rigortype/rigor-rs/issues/709)
# Subcluster: Kc
# Row provenance: the PR #1135 review finding in the issue comments
# Recorded reference/port tuples from the issue:
#   require "digest"; module Foo; Digest::SHA256 = 1; def self.m = Digest::SHA256.succ; end
#     reference and master fire call.undefined-method@4:31 for singleton(Digest::SHA256);
#     #1135 silent

require "digest"
module Foo
  Digest::SHA256 = 1
  def self.m = Digest::SHA256.succ
end
