# Issue #1465 — unannotated and non-annotation controls (must still fire).
# This file has no inline-RBS candidate annotation, so today's behavior holds:
# plain comments and `#:nodoc:` RDoc directives are not annotations.
class InlinePlainControl
  def a = 1
end
InlinePlainControl.new.a.nope

class InlineNodocLeadingControl
  #:nodoc:
  def a = 1
  # :nodoc:
  def b = 2
end
InlineNodocLeadingControl.new.a.nope
InlineNodocLeadingControl.new.b.nope

class InlineNodocTrailingControl
  def a #:nodoc:
    1
  end
end
InlineNodocTrailingControl.new.a.nope
