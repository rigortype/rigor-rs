# oracle-id: mut-soundness-matrix/open-2629-positional-remover-precision
# oracle-state: withheld(grown-floor)
# oracle-dumps: ["\"a\" | Dynamic[top] | String"]
# oracle-from: 2629
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
a = Array.new(2, "a")
a << (ARGV.empty? ? nil : "b")
a.pop
dump_type(a.first)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
