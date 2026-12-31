# oracle-id: run-point-matrix/cb-rebound-in-each
# oracle-state: stale(#1282)
# oracle-fires: flow.always-truthy-condition@13
# oracle-from: 1282
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  cur = nil
  close = -> { cur = nil }
  cur = +""
  seen = false
  %w[a b].each do |w|
    seen = true if cur.nil?
    cur ||= +""
    cur << w
    cur = cur.strip
    close.call
  end
  puts "seen" if seen
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
