# Upstream #3264 (v0.4.9) — a mutation through an element of a constant
# (`S[0] << "b"`) widens that element: the census reads the chain of
# element reads down to its root (`MutatedElementCensus`). The port widens
# the whole constant (a decline).

# Controls: no mutation; an Integer element (`Integer#<<` shifts, nothing
# is mutated in place); a read that is not a mutation.
C199 = ["a"]
C199[0].zork                 # for "a"

I199 = [1]
def sh199 = I199[0] << 3
I199[0].zork                 # for 1

R199 = ["a"]
def rd199 = R199[0].size
R199[0].zork                 # for "a"

# The retracted rows.
S199 = ["a"]
def mut199_s = S199[0] << "b"
S199[0].zork                 # silent

H199 = { a: "x" }
def mut199_h = H199[:a] << "y"
H199[:a].zork                # silent

W199 = [[1]]
def mut199_w = W199[0][0] = 2
W199[0][0].zork              # silent

B199 = ["a"]
def mut199_b = B199[0].upcase!
B199[0].zork                 # silent

F199 = ["a"]
def mut199_f = F199.first << "b"
F199[0].zork                 # silent

E199 = ["a"]
[1].each { E199[0] << "b" }
E199[0].zork                 # silent

T199 = ["a"]
def mut199_t = T199[0] << "b"
puts 1 if T199[0] == "a"     # silent
