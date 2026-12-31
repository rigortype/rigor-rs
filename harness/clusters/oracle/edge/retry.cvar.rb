# oracle-id: edge-matrix/retry/cvar
# oracle-state: stale(#1283)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_cvar(t = true)
    @@x_retry_cvar = "a"
    n = 0
    begin
    dump_type(@@x_retry_cvar)
    @@x_retry_cvar = 2
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_cvar
puts "MATRIX_DONE"
