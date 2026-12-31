# oracle-id: run-point-matrix/ic-unresolved-call-given-self
# oracle-state: stale(#3779)
# oracle-fires: flow.always-truthy-condition@13
# oracle-from: 3779
# oracle-class: ivar-content
require "rigor/testing"
include Rigor::Testing
class Other
  def run(k) = k.drain
  def to_s = (@k&.drain; "")
  def hold(k) = (@k = k; self)
end
class K
  def initialize = @xs = Array.new(3, 0)
  def drain = @xs.clear
  def helper(other) = other.run(self)
  def probe(other)
    return :was_empty if @xs.empty?
    other.run(self)
    return :emptied if @xs.size == 0
    :kept
  end
end
K.new.then { |k| p k.probe(Other.new) }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
