# oracle-id: edge-matrix/for/cvar
# oracle-state: stale(#3343)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_cvar(t = true)
    @@x_for_cvar = "a"
    for _i in [1, 2]
    dump_type(@@x_for_cvar)
    @@x_for_cvar = 2
    end
  end

end

cells = Cells.new
cells.for_cvar
puts "MATRIX_DONE"
