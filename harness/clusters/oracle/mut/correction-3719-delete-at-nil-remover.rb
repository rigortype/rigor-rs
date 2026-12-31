# oracle-id: mut-soundness-matrix/correction-3719-delete-at-nil-remover
# oracle-state: withheld(grown-floor)
# oracle-dumps: ["Dynamic[top] | String"]
# oracle-from: 3719
# oracle-group: correction
require "rigor/testing"
include Rigor::Testing
def f(n)
  a = Array.new(n, "a")
  a << nil
  a.delete_at(-1)
  dump_type(a.first)
end
f(2)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
