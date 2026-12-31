# oracle-id: edge-matrix/loop_do/cvar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def loop_do_cvar(t = true)
    @@x_loop_do_cvar = "a"
    i = 0
    loop do
    dump_type(@@x_loop_do_cvar)
    @@x_loop_do_cvar = 2
    i += 1
    break if i > 1
    end
  end

end

cells = Cells.new
cells.loop_do_cvar
puts "MATRIX_DONE"
