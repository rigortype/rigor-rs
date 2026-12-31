# oracle-id: run-point-matrix/gb-explicit-call
# oracle-state: sound
# oracle-dumps: ["\"s\"?"]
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
  o.poke
  v = $g
  dump_type(v)
end
probe(Chatty.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
