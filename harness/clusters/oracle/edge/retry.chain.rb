# oracle-id: edge-matrix/retry/chain
# oracle-state: stale(#3789)
# oracle-dump: String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    n = 0
    begin
    dump_type(o.r)
    o.r = 2
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_chain
puts "MATRIX_DONE"
