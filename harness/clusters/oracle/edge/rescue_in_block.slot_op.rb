# oracle-id: edge-matrix/rescue_in_block/slot_op
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    begin
    [1].each do
    g[:k] += 'b'
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(g[:k])
    end
  end

end

cells = Cells.new
cells.rescue_in_block_slot_op
puts "MATRIX_DONE"
