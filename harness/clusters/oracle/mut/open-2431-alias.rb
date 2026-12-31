# oracle-id: mut-soundness-matrix/open-2431-alias
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | String]"]
# oracle-from: 2431
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
c = ARGV.dup
c.clear
d = c
d << 1
c.each { |v| puts v.fdiv(2) }
dump_type(c.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
