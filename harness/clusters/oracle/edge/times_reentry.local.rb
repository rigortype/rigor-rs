# oracle-id: edge-matrix/times_reentry/local
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def times_reentry_local(t = true)
    x = "a"
    2.times do
    dump_type(x)
    x = 2
    end
  end

end

cells = Cells.new
cells.times_reentry_local
puts "MATRIX_DONE"
