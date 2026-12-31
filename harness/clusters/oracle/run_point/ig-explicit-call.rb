# oracle-id: run-point-matrix/ig-explicit-call
# oracle-state: sound
# oracle-dumps: ["\"s\"?"]
# oracle-from: 3779
# oracle-class: ivar-binding
require "rigor/testing"
include Rigor::Testing
class Poker
  def hold(c) = (@c = c; self)
  def poke(c) = c.wipe
  def to_s = (@c.wipe; "x")
end
class Cell
  def initialize = @v = "s"
  def wipe = @v = nil
  def probe(o)
    return unless @v.is_a?(String)
    o.poke(self)
    v = @v
    dump_type(v)
  end
end
Cell.new.then { |c| c.probe(Poker.new.hold(c)) }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
