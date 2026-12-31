# oracle-id: edge-matrix/retry/ivar
# oracle-state: sound
# oracle-dump: Integer | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_ivar(t = true)
    @x_retry_ivar = "a"
    n = 0
    begin
    dump_type(@x_retry_ivar)
    @x_retry_ivar = 2
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_ivar
puts "MATRIX_DONE"
