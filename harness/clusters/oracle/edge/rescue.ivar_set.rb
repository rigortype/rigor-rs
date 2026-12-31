# oracle-id: edge-matrix/rescue/ivar_set
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_ivar_set(t = true)
    @y_rescue_ivar_set = "a"
    begin
    instance_variable_set(:@y_rescue_ivar_set, 2)
    Integer('x')
    rescue ArgumentError
    dump_type(@y_rescue_ivar_set)
    end
  end

end

cells = Cells.new
cells.rescue_ivar_set
puts "MATRIX_DONE"
