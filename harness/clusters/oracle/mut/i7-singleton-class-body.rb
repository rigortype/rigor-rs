# oracle-id: mut-soundness-matrix/i7-singleton-class-body
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: i7
# oracle-group: definer-route
require "rigor/testing"
include Rigor::Testing
a = [1]
class << a; def first = (self << "s"; self[0]); end
a.first
puts a.last.bytesize
dump_type(a.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
