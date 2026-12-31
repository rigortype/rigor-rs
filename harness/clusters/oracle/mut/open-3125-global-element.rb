# oracle-id: mut-soundness-matrix/open-3125-global-element
# oracle-state: stale(#3125)
# oracle-dumps: ["{ a: [0] }"]
# oracle-from: 3125
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
$h = { a: [0] }
[1].each { |x| $h[:a] << x }
dump_type($h)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
