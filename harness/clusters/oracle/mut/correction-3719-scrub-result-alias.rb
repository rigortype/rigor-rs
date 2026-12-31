# oracle-id: mut-soundness-matrix/correction-3719-scrub-result-alias
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 3719
# oracle-group: correction
require "rigor/testing"
include Rigor::Testing
s = +"ab"
t = s.scrub!
t << "Z"
dump_type(s.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
