# oracle-id: mut-soundness-matrix/open-2633-overridden-new
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["{ k: Dynamic[top] }"]
# oracle-from: 2633
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Opts
  def self.new(*) = allocate.tap { _1.send(:initialize) }
  def add(h) = h[:k] = 1
end
opts = { k: nil }
Opts.new.add(opts)
puts "set" if opts[:k]
dump_type(opts.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
