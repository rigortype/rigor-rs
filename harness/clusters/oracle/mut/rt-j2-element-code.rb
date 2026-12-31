# oracle-id: mut-soundness-matrix/rt-j2-element-code
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Probe
  attr_accessor :list
  def ==(other) = (list.clear; false)
end
def m
  xs = Array.new(1) { Probe.new }
  return if xs.empty?
  xs.first.list = xs
  xs.include?(:x)
  puts "emptied" if xs.size == 0
  dump_type(xs.dup)
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
