# oracle-id: edge-matrix/ensure_raised/cvar
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_cvar(t = true)
    @@x_ensure_raised_cvar = "a"
    begin
    begin
    @@x_ensure_raised_cvar = 2
    Integer('x')
    ensure
    dump_type(@@x_ensure_raised_cvar)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_cvar
puts "MATRIX_DONE"
