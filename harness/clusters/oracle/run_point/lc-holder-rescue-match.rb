# oracle-id: run-point-matrix/lc-holder-rescue-match
# oracle-state: stale(#3755)
# oracle-fires: flow.always-truthy-condition@14
# oracle-from: 3755
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
class Trap
  def self.arm(a) = @a = a
  def self.===(_error) = (@a.clear; true)
end
def probe(n)
  xs = Array.new(n, 0)
  Trap.arm(xs)
  return :was_empty if xs.empty?
  begin
    raise "x"
  rescue Trap
    nil
  end
  return :emptied if xs.size == 0
  :kept
end
p probe(2)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
