# oracle-id: edge-matrix/rescue_modifier/local
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_modifier_local(t = true)
    x = "a"
    (x = 2; Integer('x')) rescue dump_type(x)
  end

end

cells = Cells.new
cells.rescue_modifier_local
puts "MATRIX_DONE"
