# oracle-id: edge-matrix/rescue_modifier/ivar_set
# oracle-state: stale(#2806)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def rescue_modifier_ivar_set(t = true)
    @y_rescue_modifier_ivar_set = "a"
    (instance_variable_set(:@y_rescue_modifier_ivar_set, 2); Integer('x')) rescue dump_type(@y_rescue_modifier_ivar_set)
  end

end

cells = Cells.new
cells.rescue_modifier_ivar_set
puts "MATRIX_DONE"
