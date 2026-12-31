# oracle-id: edge-matrix/ensure_raised/chain
# oracle-state: withheld(untyped-attribute)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    begin
    begin
    o.r = 2
    Integer('x')
    ensure
    dump_type(o.r)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_chain
puts "MATRIX_DONE"
