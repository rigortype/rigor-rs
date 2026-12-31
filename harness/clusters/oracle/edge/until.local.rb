# oracle-id: edge-matrix/until/local
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def until_local(t = true)
    x = "a"
    i = 0
    until i > 1
    dump_type(x)
    x = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.until_local
puts "MATRIX_DONE"
