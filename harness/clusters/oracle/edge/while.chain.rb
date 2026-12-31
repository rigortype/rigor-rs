# oracle-id: edge-matrix/while/chain
# oracle-state: stale(#3789)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    i = 0
    while i < 2
    dump_type(o.r)
    o.r = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.while_chain
puts "MATRIX_DONE"
