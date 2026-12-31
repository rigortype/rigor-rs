# oracle-id: edge-matrix/rescue/cvar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_cvar(t = true)
    @@x_rescue_cvar = "a"
    begin
    @@x_rescue_cvar = 2
    Integer('x')
    rescue ArgumentError
    dump_type(@@x_rescue_cvar)
    end
  end

end

cells = Cells.new
cells.rescue_cvar
puts "MATRIX_DONE"
