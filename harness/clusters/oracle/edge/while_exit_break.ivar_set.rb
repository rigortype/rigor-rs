# oracle-id: edge-matrix/while_exit_break/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_ivar_set(t = true)
    @y_while_exit_break_ivar_set = "a"
    while t
    instance_variable_set(:@y_while_exit_break_ivar_set, 2)
    break
    end
    dump_type(@y_while_exit_break_ivar_set)
  end

end

cells = Cells.new
cells.while_exit_break_ivar_set
puts "MATRIX_DONE"
