# oracle-id: edge-matrix/after_rescue/cvar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_cvar(t = true)
    @@x_after_rescue_cvar = "a"
    begin
    @@x_after_rescue_cvar = 2
    Integer('x')
    rescue ArgumentError
    end
    dump_type(@@x_after_rescue_cvar)
  end

end

cells = Cells.new
cells.after_rescue_cvar
puts "MATRIX_DONE"
