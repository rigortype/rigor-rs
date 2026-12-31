# oracle-id: run-point-matrix/lc-param-symbol-block-pass
# oracle-state: stale(#3351)
# oracle-fires: flow.always-truthy-condition@9
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
class Tap
  def initialize(a) = @a = a
  def children = @a.clear
end
def probe(xs, nodes)
  return :not_array unless xs.is_a?(Array)
  return :was_empty if xs.empty?
  nodes.each(&:children)
  return :emptied if xs.size == 0
  :kept
end
xs = [0]
p probe(xs, [Tap.new(xs)])
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
