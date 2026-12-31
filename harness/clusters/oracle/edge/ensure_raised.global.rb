# oracle-id: edge-matrix/ensure_raised/global
# oracle-state: sound
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_global(t = true)
    $em_ensure_raised_global = "a"
    begin
    begin
    $em_ensure_raised_global = 2
    Integer('x')
    ensure
    dump_type($em_ensure_raised_global)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_global
puts "MATRIX_DONE"
