# oracle-id: edge-matrix/rescue_modifier/slot
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_modifier_slot(t = true)
    h = {}
    h[:k] ||= "a"
    (h[:k] = 2; Integer('x')) rescue dump_type(h[:k])
  end

end

cells = Cells.new
cells.rescue_modifier_slot
puts "MATRIX_DONE"
