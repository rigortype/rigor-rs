# oracle-id: edge-matrix/rescue_modifier/cvar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_modifier_cvar(t = true)
    @@x_rescue_modifier_cvar = "a"
    (@@x_rescue_modifier_cvar = 2; Integer('x')) rescue dump_type(@@x_rescue_modifier_cvar)
  end

end

cells = Cells.new
cells.rescue_modifier_cvar
puts "MATRIX_DONE"
