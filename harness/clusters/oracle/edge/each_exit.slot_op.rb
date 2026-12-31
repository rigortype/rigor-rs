# oracle-id: edge-matrix/each_exit/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    [1, 2].each do
    g[:k] += 'b'
    end
    dump_type(g[:k])
  end

end

cells = Cells.new
cells.each_exit_slot_op
puts "MATRIX_DONE"
