# oracle-id: edge-matrix/times_reentry/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def times_reentry_ivar(t = true)
    @x_times_reentry_ivar = "a"
    2.times do
    dump_type(@x_times_reentry_ivar)
    @x_times_reentry_ivar = 2
    end
  end

end

cells = Cells.new
cells.times_reentry_ivar
puts "MATRIX_DONE"
