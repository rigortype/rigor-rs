# Issue: rigor-rs#709 (https://github.com/rigortype/rigor-rs/issues/709)
# Subcluster: Kc
# Row provenance: the PR #1135 review round-2 finding in the issue comments
# Recorded reference/port tuples from the issue:
#   reference fires call.undefined-method@7:32 undefined method 'spni' for Digest::SHA256;
#     master and #1135 silent (the owner walk stops at Foo::Digest, where the tail misses)

class Base; class SHA256; end; end
module Lib; class Digest < Base; end; end
module Foo
  module Digest; end
  class Bar
    include Lib
    def m = Digest::SHA256.new.spni
  end
end
