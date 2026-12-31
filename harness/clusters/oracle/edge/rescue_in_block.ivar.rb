# oracle-id: edge-matrix/rescue_in_block/ivar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_ivar(t = true)
    @x_rescue_in_block_ivar = "a"
    begin
    [1].each do
    @x_rescue_in_block_ivar = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(@x_rescue_in_block_ivar)
    end
  end

end

cells = Cells.new
cells.rescue_in_block_ivar
puts "MATRIX_DONE"
