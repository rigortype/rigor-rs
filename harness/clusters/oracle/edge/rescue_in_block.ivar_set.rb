# oracle-id: edge-matrix/rescue_in_block/ivar_set
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_ivar_set(t = true)
    @y_rescue_in_block_ivar_set = "a"
    begin
    [1].each do
    instance_variable_set(:@y_rescue_in_block_ivar_set, 2)
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(@y_rescue_in_block_ivar_set)
    end
  end

end

cells = Cells.new
cells.rescue_in_block_ivar_set
puts "MATRIX_DONE"
