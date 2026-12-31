# oracle-id: mut-soundness-matrix/open-2625-holder-scan-precision
# oracle-state: sound
# oracle-dumps: ["\"a\"?"]
# oracle-from: 2625
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
lines = ["a", nil]
lines.compact!
puts(lines)
dump_type(lines.first)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
