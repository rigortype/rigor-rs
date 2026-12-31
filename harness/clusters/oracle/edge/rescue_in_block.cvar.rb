# oracle-id: edge-matrix/rescue_in_block/cvar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_in_block_cvar(t = true)
    @@x_rescue_in_block_cvar = "a"
    begin
    [1].each do
    @@x_rescue_in_block_cvar = 2
    raise ArgumentError
    end
    rescue ArgumentError
    dump_type(@@x_rescue_in_block_cvar)
    end
  end

end

cells = Cells.new
cells.rescue_in_block_cvar
puts "MATRIX_DONE"
