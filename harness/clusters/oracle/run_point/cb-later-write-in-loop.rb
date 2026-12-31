# oracle-id: run-point-matrix/cb-later-write-in-loop
# oracle-state: withheld(closure-written-local)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe(items)
  last = nil
  hooks = []
  items.each do |item|
    hooks << -> { v = last; dump_type(v) }
    last = item.to_s
  end
  hooks
end
probe(%w[a]).each(&:call)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
