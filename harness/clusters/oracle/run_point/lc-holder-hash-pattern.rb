# oracle-id: run-point-matrix/lc-holder-hash-pattern
# oracle-state: stale(#3755)
# oracle-fires: flow.always-truthy-condition@6
# oracle-from: 3755
# oracle-class: local-content
# oracle-prelude: drain
require "rigor/testing"
include Rigor::Testing
class Drain
  def initialize(a) = @a = a
  def poke = @a.clear
  def to_a = (@a.clear; [])
  def to_ary = (@a.clear; [])
  def to_hash = (@a.clear; {})
  def to_proc = (@a.clear; proc {})
  def to_s = (@a.clear; "")
  def to_str = (@a.clear; "")
  def each = (@a.clear; nil)
  def ==(_other) = (@a.clear; false)
  def ===(_other) = (@a.clear; true)
  def <=>(_other) = (@a.clear; 0)
  def hash = (@a.clear; 1)
  def coerce(n) = (@a.clear; [n, 1])
  def deconstruct = (@a.clear; [])
  def deconstruct_keys(_keys) = (@a.clear; {})
  def respond_to_missing?(*) = (@a.clear; false)
  def ! = (@a.clear; false)
end
class Holder
  def initialize(d = nil) = @d = d
  def keep(d) = @d = d
  def run = @d&.poke
end
def probe(n)
  xs = Array.new(n, 0)
  o = Drain.new(xs)
  return :was_empty if xs.empty?
  case o; in { a: 1 } then 1; else 2; end
  return :emptied if xs.size == 0
  :kept
end
p probe(2)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
