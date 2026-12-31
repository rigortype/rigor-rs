# oracle-id: edge-matrix/until/cvar
# oracle-state: stale(#3789)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def until_cvar(t = true)
    @@x_until_cvar = "a"
    i = 0
    until i > 1
    dump_type(@@x_until_cvar)
    @@x_until_cvar = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.until_cvar
puts "MATRIX_DONE"
