# oracle-id: edge-matrix/begin_end_while/cvar
# oracle-state: stale(#3789)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def begin_end_while_cvar(t = true)
    @@x_begin_end_while_cvar = "a"
    i = 0
    begin
    dump_type(@@x_begin_end_while_cvar)
    @@x_begin_end_while_cvar = 2
    i += 1
    end while i < 2
  end

end

cells = Cells.new
cells.begin_end_while_cvar
puts "MATRIX_DONE"
