# oracle-id: edge-matrix/times_reentry/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def times_reentry_ivar_set(t = true)
    @y_times_reentry_ivar_set = "a"
    2.times do
    dump_type(@y_times_reentry_ivar_set)
    instance_variable_set(:@y_times_reentry_ivar_set, 2)
    end
  end

end

cells = Cells.new
cells.times_reentry_ivar_set
puts "MATRIX_DONE"
