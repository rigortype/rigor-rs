# oracle-id: edge-matrix/rescue/ivar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_ivar(t = true)
    @x_rescue_ivar = "a"
    begin
    @x_rescue_ivar = 2
    Integer('x')
    rescue ArgumentError
    dump_type(@x_rescue_ivar)
    end
  end

end

cells = Cells.new
cells.rescue_ivar
puts "MATRIX_DONE"
