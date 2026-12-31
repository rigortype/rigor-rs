# oracle-id: run-point-matrix/cb-later-flag
# oracle-state: withheld(later-write-capture)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3759
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  flag = false
  hook = lambda do
    v = flag
    dump_type(v)
    flag ? :y : :n
  end
  flag = true
  hook.call
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
