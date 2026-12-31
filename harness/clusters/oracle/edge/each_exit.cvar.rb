# oracle-id: edge-matrix/each_exit/cvar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_cvar(t = true)
    @@x_each_exit_cvar = "a"
    [1, 2].each do
    @@x_each_exit_cvar = 2
    end
    dump_type(@@x_each_exit_cvar)
  end

end

cells = Cells.new
cells.each_exit_cvar
puts "MATRIX_DONE"
