# oracle-id: mut-soundness-matrix/open-2494-yield
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 2494
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def run
  a = +""
  yield a
  puts "filled" if a.length > 0
  dump_type(a.dup)
end
run { |s| s << "x" }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
