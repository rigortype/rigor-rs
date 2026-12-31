# oracle-id: edge-matrix/retry/global
# oracle-state: stale(#1283)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_global(t = true)
    $em_retry_global = "a"
    n = 0
    begin
    dump_type($em_retry_global)
    $em_retry_global = 2
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_global
puts "MATRIX_DONE"
