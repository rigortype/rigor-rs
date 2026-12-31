# oracle-id: run-point-matrix/cb-nested-writer
# oracle-state: withheld(closure-written-local)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  state = nil
  set = -> { -> { state = "s" } }
  get = -> { v = state; dump_type(v) }
  set.call.call
  get.call
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
