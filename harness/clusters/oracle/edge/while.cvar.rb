# oracle-id: edge-matrix/while/cvar
# oracle-state: stale(#3789)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_cvar(t = true)
    @@x_while_cvar = "a"
    i = 0
    while i < 2
    dump_type(@@x_while_cvar)
    @@x_while_cvar = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.while_cvar
puts "MATRIX_DONE"
