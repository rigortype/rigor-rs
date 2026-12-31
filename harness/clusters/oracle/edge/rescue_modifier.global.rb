# oracle-id: edge-matrix/rescue_modifier/global
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_modifier_global(t = true)
    $em_rescue_modifier_global = "a"
    ($em_rescue_modifier_global = 2; Integer('x')) rescue dump_type($em_rescue_modifier_global)
  end

end

cells = Cells.new
cells.rescue_modifier_global
puts "MATRIX_DONE"
