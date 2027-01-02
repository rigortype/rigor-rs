# Issue #4077 (rigor-rs#1517) — a method's own type variable shadows the
# receiver class's of the same name on the return path: `[T] (T) -> T` on a
# `ShadowBox[Integer]` binds `T` from the argument, not to `Integer`. Every
# class lives only in `sig/` (a method the project source defines on the
# resolved class declines argument binding).

# Bound from the argument, not to Box's Integer.
ShadowFactory.box.plain("s") { |v| nil }.nope         # for "s"
ShadowFactory.box.plain(1.5) { }.nope                 # for 1.5

# An unbound method variable is Dynamic[top] — silent.
ShadowFactory.box.unbound.nope                        # silent

# Control: a non-shadowing method still reads the class's Integer.
ShadowFactory.box.get.nope                            # for Integer

# Shadowed beside a class variable: the tuple keeps the argument and the
# class's other parameter.
ShadowFactory.pair.mix("s").nope                      # for ["s", Symbol]
ShadowFactory.pair.mix("s").last.nope                 # for Symbol
ShadowFactory.pair.both("s", 1.5).first.nope          # for "s"
ShadowFactory.pair.both("s", 1.5).last.nope           # for 1.5

# RBS's definition builder captured the class's `U`/`T` under the method's own
# variable in every overload below, so each reads Dynamic[top] — silent.
ShadowFactory.cx.only_class("s").nope                 # silent
ShadowFactory.cx.ov("k", 5).nope                      # silent
ShadowFactory.cx.ov("k", 5, 6).nope                   # silent

# Arms classified one by one: the second is its own T, the third declares no
# variable and reads the class's binding.
ShadowFactory.cx.ov(:k, 5, 6).nope                    # for 5 | 6
ShadowFactory.cx.ov(1.5).nope                         # for Integer

# `Enumerable[U]` on classes whose own parameter is `U`: `each_with_object` is
# built as `[U] (U) -> Enumerator[[U, U], U]`, so `U` is captured.
ShadowFactory.ucoll.each_with_object(String.new).nope # for Enumerator[[Dynamic[top], Dynamic[top]], Dynamic[top]]
ShadowFactory.hash.each_with_object(String.new).nope  # for Enumerator[[[Symbol, Dynamic[top]], Dynamic[top]], Dynamic[top]]
ShadowFactory.pairs.each_with_object(String.new).nope # for Enumerator[[[Symbol, Dynamic[top]], Dynamic[top]], Dynamic[top]]

# Generic-superclass substitution: `ShadowBox[Integer]`'s `T` is Integer in the
# inherited methods, while `plain`'s own `[T]` stays the argument's type.
ShadowFactory.int_box.plain("s") { }.nope             # for "s"
ShadowFactory.int_box.get.nope                        # for Integer
ShadowFactory.int_box.unbound.nope                    # silent
