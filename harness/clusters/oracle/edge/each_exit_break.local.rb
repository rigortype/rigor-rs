# oracle-id: edge-matrix/each_exit_break/local
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_break_local(t = true)
    x = "a"
    [1, 2].each do
    if t
    x = 2
    break
    end
    end
    dump_type(x)
  end

end

cells = Cells.new
cells.each_exit_break_local
puts "MATRIX_DONE"
