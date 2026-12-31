# oracle-id: mut-soundness-matrix/open-2632-constant-send
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Hash"]
# oracle-from: 2632
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Helper
  def self.fill(h) = h[:k] = 1
end
opts = { k: nil }
Helper.send(:fill, opts)
puts "set" if opts[:k]
dump_type(opts.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
