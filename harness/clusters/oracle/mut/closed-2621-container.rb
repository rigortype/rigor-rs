# oracle-id: mut-soundness-matrix/closed-2621-container
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array[Dynamic[top] | Integer | nil]"]
# oracle-from: 2608, 2621
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m
  a = [1, nil]
  h = { k: a }
  a.compact!
  h[:k] << nil
  puts "nil" if a.last.nil?
  dump_type(a.dup)
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
