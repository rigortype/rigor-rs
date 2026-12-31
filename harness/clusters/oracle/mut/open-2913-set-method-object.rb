# oracle-id: mut-soundness-matrix/open-2913-set-method-object
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 2913
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
require "set"
s = Set[1, 2]
s.method(:clear).call
puts "empty" if s.empty?
dump_type(s.size)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
