# Issue: rigor-rs#132 (https://github.com/rigortype/rigor-rs/issues/132)
# Subcluster: F1e
# Row provenance: fence row in comment 1
# Recorded reference/port tuples from the issue:
#   reference: silent on the k1/k2/k8 probes; port: fires `for Hash`/`for Array`/`for Hash` as the inline comments record
#   port: undefined method `frob_k1' for Hash
#   `insert` is not a content adder in the port
#   port: … for Array
#   port: … for Hash

def k1(flag)            # store KEY class carries no evidence
  h = {}; h['a'] = 1; h[:b] = 1 if flag
  h.frob_k1             # port: undefined method `frob_k1' for Hash
end
def k2(flag)            # `insert` is not a content adder in the port
  a = []; a.insert(0, 'x'); a.insert(0, 1) if flag
  a.frob_k2             # port: … for Array
end
def k8(flag)            # a value typing Dynamic (unregistered class) contributes nothing
  h = {}; h['a'] = 1; h['b'] = 1..3 if flag
  h.frob_k8             # port: … for Hash
end
