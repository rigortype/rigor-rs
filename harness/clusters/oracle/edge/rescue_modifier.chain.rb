# oracle-id: edge-matrix/rescue_modifier/chain
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_modifier_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    (o.r = 2; Integer('x')) rescue dump_type(o.r)
  end

end

cells = Cells.new
cells.rescue_modifier_chain
puts "MATRIX_DONE"
