# oracle-id: edge-matrix/each_reentry/local
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_local(t = true)
    x = "a"
    [1, 2].each do
    dump_type(x)
    x = 2
    end
  end

end

cells = Cells.new
cells.each_reentry_local
puts "MATRIX_DONE"
