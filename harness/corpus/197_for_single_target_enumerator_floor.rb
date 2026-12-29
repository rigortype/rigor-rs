# Upstream #3256 (v0.4.9) — a single `for` target over an Enumerator whose
# element is a tuple of two or more slots binds `Dynamic[top]`
# (`enumerator_floor`): `Enumerator[[A, B]]` does not say whether its
# `each` yields two values or one array.
for v1 in { a: 1 }.each
  v1.zork                    # silent
end
for v2 in { a: 1 }.each_pair
  v2.zork                    # silent
end
for v3 in [1, 2].each_with_index
  v3.zork                    # silent
end
for v4 in [[1, 2]].each
  v4.zork                    # silent
end
for v5 in [[1, 2]].lazy
  v5.zork                    # silent
end

# Controls: no enumerator in between, a one-slot element, a multi-target.
for c1 in [[1, 2]]
  c1.zork                    # for [1, 2]
end
for c2 in { a: 1 }
  c2.zork                    # for [:a, 1]
end
for c3 in [1, 2].each
  c3.zork                    # for 1 | 2
end
for c4 in [[1]].each
  c4.zork                    # for [1]
end
for c5, c6 in { a: 1 }.each
  c5.zork                    # for :a
  c6.zork                    # for 1
end
