# oracle-id: edge-matrix/each_reentry/cvar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_cvar(t = true)
    @@x_each_reentry_cvar = "a"
    [1, 2].each do
    dump_type(@@x_each_reentry_cvar)
    @@x_each_reentry_cvar = 2
    end
  end

end

cells = Cells.new
cells.each_reentry_cvar
puts "MATRIX_DONE"
