# frozen_string_literal: false
# Issue: rigor-rs#1067 (https://github.com/rigortype/rigor-rs/issues/1067)
# Subcluster: F1g
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Reference: `undefined method `foo' for 1`; port: silent. Same family: `a, z = ARGV` (reference `for String`) and `a, z = [1, 2][0, 2]` (reference `for 2`). `multi_target_binder.rs` already documents this reference surface as unported (`array_element_type` / `decompose_array` plus the optimistic-mark question).
#   Reference: `call.undefined-method@2:5 [error] undefined method `foo' for nil`; port: silent. Also `a.foo` should report `for 1`, and `for a, z in [[1, 2]]; z.foo; end` should report `for 2`. The review notes that `bind_multi_targets` reach

a, z = Array.new(2, 1)
z.foo
