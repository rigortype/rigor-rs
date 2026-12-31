# oracle-id: run-point-matrix/cb-flag-set-by-called-lambda
# oracle-state: stale(#1282)
# oracle-fires: flow.always-truthy-condition@6
# oracle-from: 1282
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  done = false
  finish = -> { done = true }
  done = false
  finish.call
  done ? :y : :n
end
p probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
