# oracle-id: run-point-matrix/kb-puts
# oracle-state: stale(#3779)
# oracle-dumps: ["String"]
# oracle-from: 3779
# oracle-class: constant-binding
require "rigor/testing"
include Rigor::Testing
class Chatty
  def to_s = (poke; "x")
  def poke = Object.const_set(:SEP, nil)
end
SEP = "s".dup.then { |s| s.empty? ? nil : s }
def probe(o)
  return unless SEP
  puts o
  v = SEP
  dump_type(v)
end
$VERBOSE = nil
probe(Chatty.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
