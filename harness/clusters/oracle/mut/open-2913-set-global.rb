# oracle-id: mut-soundness-matrix/open-2913-set-global
# oracle-state: stale(#2913)
# oracle-dumps: ["2"]
# oracle-from: 2913
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
require "set"
$g = Set[1, 2]
def gdrain = $g.clear
gdrain
dump_type($g.size)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
