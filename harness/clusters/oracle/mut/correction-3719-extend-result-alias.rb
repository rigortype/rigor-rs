# oracle-id: mut-soundness-matrix/correction-3719-extend-result-alias
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 3719
# oracle-group: correction
require "rigor/testing"
include Rigor::Testing
module Grow3719
end
a = [1]
b = a.extend(Grow3719)
b << "s"
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
