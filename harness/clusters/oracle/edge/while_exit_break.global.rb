# oracle-id: edge-matrix/while_exit_break/global
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_global(t = true)
    $em_while_exit_break_global = "a"
    while t
    $em_while_exit_break_global = 2
    break
    end
    dump_type($em_while_exit_break_global)
  end

end

cells = Cells.new
cells.while_exit_break_global
puts "MATRIX_DONE"
