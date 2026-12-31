# oracle-id: mut-soundness-matrix/open-1251-string-union
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 1251
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def reset(s) = s.replace("")
c = ["ab", "cd"].sample.dup
reset(c)
puts "empty" if c.size == 0
dump_type(c.size)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
