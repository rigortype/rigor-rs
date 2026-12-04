# Issue #188 — a `def` inside the dynamic base of a constant-path write is
# still reached by the reference's def-attribution walk. It binds under the
# enclosing owner: top level here, the reopened class in a class body, and the
# eval receiver (instance side for `class_eval`, singleton side for
# `instance_eval`).

# SILENT: the base's def files at top level, so this exact call resolves.
(def dyn_const_path_top = 1; Object)::Foo = 1
dyn_const_path_top

# ROW: a different top-level name still fires.
other_const_path_top

# SILENT: inside the reopening the base's def files on String's instance side.
class String
  (def dyn_const_path_class = 1; Object)::Foo = 1
end
"x".dyn_const_path_class

# ROW: another name on the same receiver still fires.
"x".other_const_path_string

# SILENT: class_eval binds the base's def on the receiver's instance side.
String.class_eval do
  (def dyn_const_path_eval = 1; Object)::Foo = 1
end
"x".dyn_const_path_eval

# SILENT / ROW pair: instance_eval binds the singleton side only.
String.instance_eval do
  (def dyn_const_path_ieval = 1; Object)::Foo = 1
end
String.dyn_const_path_ieval
"x".dyn_const_path_ieval

# ROW: a class nested inside the base owns its own def; it does not become a
# top-level method.
(class HiddenConstPath; def hidden_const_path_m = 1; end; Object)::Foo = 1
hidden_const_path_m
