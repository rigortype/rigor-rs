# oracle-id: mut-soundness-matrix/open-2393-fetch-reader
# oracle-state: stale(#2393)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 2393
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
require "set"
hf = { k: Set["a"] }
hf.fetch(:k).add(1)
puts "in" if hf[:k].include?(1)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
