# oracle-id: mut-soundness-matrix/open-2641-part-hand-off
# oracle-state: stale(#2641)
# oracle-fires: call.undefined-method@5
# oracle-from: 2641
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def poke(l) = l << "s"
def run_it(h) = poke(h[:list])
opts = { list: [1] }
run_it(opts)
puts opts[:list].last.bytesize
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
