# oracle-id: run-point-matrix/lc-param-inert-control
# oracle-state: sound
# oracle-fires: flow.always-truthy-condition@5
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
def probe(xs)
  return :not_array unless xs.is_a?(Array)
  return :was_empty if xs.empty?
  n = 1 + 2
  return :emptied if xs.size == 0
  n
end
p probe([0])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
