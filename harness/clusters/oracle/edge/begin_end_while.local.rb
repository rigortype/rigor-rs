# oracle-id: edge-matrix/begin_end_while/local
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def begin_end_while_local(t = true)
    x = "a"
    i = 0
    begin
    dump_type(x)
    x = 2
    i += 1
    end while i < 2
  end

end

cells = Cells.new
cells.begin_end_while_local
puts "MATRIX_DONE"
