# Issue #1465 — N9 inline-RBS decline at the v0.4.9 pin.
# The pinned reference ignores inline annotations (it has no rbs-inline gem),
# while the port now treats annotated members as declared-but-unread. Every
# annotated row below is a v0.4.9-pin coverage loss (the reference fires, the
# port stays silent); the unannotated controls are in 206.
class InlineDeclineReturn
  #: () -> untyped
  def a = 1
end
InlineDeclineReturn.new.a.nope

class InlineDeclineContradict
  #: () -> Integer
  def a = "s"
end
InlineDeclineContradict.new.a.succ
InlineDeclineContradict.new.a.upcase

class InlineDeclineParam
  # @rbs x: Integer
  # @rbs return: String
  def b(x) = x.to_s
end
InlineDeclineParam.new.b("s")
InlineDeclineParam.new.b(1).nope

class InlineDeclineAttr
  attr_reader :name #: String?
  def initialize = @name = "x"
end
InlineDeclineAttr.new.name.upcase

#: (Integer) -> String
def inline_conv(x) = x.to_s
inline_conv("s")
inline_conv(1).nope

# @rbs generic T
class InlineGenericClass
  def a = 1
end
InlineGenericClass.new.a.nope

# @rbs inherits Object
class InlineInheritsClass
  def a = "s"
end
InlineInheritsClass.new.a.nope

# @rbs! type inline_embedded = Integer
class InlineEmbeddedClass
  def a = 1
end
InlineEmbeddedClass.new.a.nope

# @rbs module-self Kernel
module InlineModuleSelf
  def a = 1
end
InlineModuleSelf.new.a.nope

# Sibling control: an annotation on one member does not decline its siblings.
class InlineSiblingControl
  #: () -> untyped
  def a = 1
  def b = 2
end
InlineSiblingControl.new.a.nope
InlineSiblingControl.new.b.nope
