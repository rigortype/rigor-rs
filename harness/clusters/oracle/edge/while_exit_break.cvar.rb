# oracle-id: edge-matrix/while_exit_break/cvar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_cvar(t = true)
    @@x_while_exit_break_cvar = "a"
    while t
    @@x_while_exit_break_cvar = 2
    break
    end
    dump_type(@@x_while_exit_break_cvar)
  end

end

cells = Cells.new
cells.while_exit_break_cvar
puts "MATRIX_DONE"
