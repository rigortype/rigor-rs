# oracle-id: mut-soundness-matrix/open-3457-no-probe
# oracle-state: sound
# oracle-dumps: ["2 | 3"]
# oracle-from: 3457
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def tup(flag) = flag ? [1, 2] : [3]
t = tup(ARGV.empty?)
dump_type(t[1])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
