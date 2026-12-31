# oracle-id: edge-matrix/rescue_in_block/global
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_global(t = true)
    $em_rescue_in_block_global = "a"
    begin
    [1].each do
    $em_rescue_in_block_global = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type($em_rescue_in_block_global)
    end
  end

end

cells = Cells.new
cells.rescue_in_block_global
puts "MATRIX_DONE"
