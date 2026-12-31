# oracle-id: edge-matrix/while_exit_break/local
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_local(t = true)
    x = "a"
    while t
    x = 2
    break
    end
    dump_type(x)
  end

end

cells = Cells.new
cells.while_exit_break_local
puts "MATRIX_DONE"
