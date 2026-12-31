# oracle-id: run-point-matrix/gb-interpolation
# oracle-state: stale(#3779)
# oracle-dumps: ["\"s\""]
# oracle-from: 3779
# oracle-class: global-binding
require "rigor/testing"
include Rigor::Testing
class Chatty
  def to_s = ($g = nil; "x")
  def poke = ($g = nil)
end
$g = "s"
def probe(o)
  return unless $g
  _s = "#{o}"
  v = $g
  dump_type(v)
end
probe(Chatty.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
