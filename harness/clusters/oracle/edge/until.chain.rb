# oracle-id: edge-matrix/until/chain
# oracle-state: stale(#3789)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def until_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    i = 0
    until i > 1
    dump_type(o.r)
    o.r = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.until_chain
puts "MATRIX_DONE"
