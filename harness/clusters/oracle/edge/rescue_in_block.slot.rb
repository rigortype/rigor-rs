# oracle-id: edge-matrix/rescue_in_block/slot
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_slot(t = true)
    h = {}
    h[:k] ||= "a"
    begin
    [1].each do
    h[:k] = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(h[:k])
    end
  end

end

cells = Cells.new
cells.rescue_in_block_slot
puts "MATRIX_DONE"
