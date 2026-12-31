# oracle-id: edge-matrix/loop_do/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def loop_do_ivar_set(t = true)
    @y_loop_do_ivar_set = "a"
    i = 0
    loop do
    dump_type(@y_loop_do_ivar_set)
    instance_variable_set(:@y_loop_do_ivar_set, 2)
    i += 1
    break if i > 1
    end
  end

end

cells = Cells.new
cells.loop_do_ivar_set
puts "MATRIX_DONE"
