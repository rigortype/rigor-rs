# oracle-id: edge-matrix/ensure_raised/ivar_set
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_ivar_set(t = true)
    @y_ensure_raised_ivar_set = "a"
    begin
    begin
    instance_variable_set(:@y_ensure_raised_ivar_set, 2)
    Integer('x')
    ensure
    dump_type(@y_ensure_raised_ivar_set)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_ivar_set
puts "MATRIX_DONE"
