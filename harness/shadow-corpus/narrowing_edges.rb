x = make_value
if x
  bare_truthy = x
  bare_truthy
end
if !x
  bare_falsey = x
  bare_falsey
end

isa_x = make_value
if isa_x.is_a?(Integer)
  isa_arm = isa_x
  isa_arm
else
  not_isa_arm = isa_x
  not_isa_arm
end
kind_x = make_value
if kind_x.kind_of?(String)
  kind_arm = kind_x
  kind_arm
end
instance_x = make_value
if instance_x.instance_of?(Float)
  instance_arm = instance_x
  instance_arm
end
caseeq_x = make_value
if Integer === caseeq_x
  case_eq_arm = caseeq_x
  case_eq_arm
end

y = flag ? "s" : nil
if assigned = flag ? "a" : nil
  assigned_truthy = assigned
  assigned_truthy
else
  assigned_falsey = assigned
  assigned_falsey
end
if y
  truthy_union = y
  truthy_union
else
  falsey_union = y
  falsey_union
end
if !y
  negated_falsey = y
  negated_falsey
else
  negated_truthy = y
  negated_truthy
end
if y&.upcase
  safe_nav_arm = y
  safe_nav_arm
end
if y&.upcase.present?
  present_chain = y
  present_chain
end
if /s/ === y
  regexp_arm = y
  regexp_arm
end
range_subject = make_value
if (1..3) === range_subject
  range_arm = range_subject
  range_arm
end
unless y&.upcase.nil?
  chain_proof = y
  chain_proof
end
if y&.length == 1
  safe_eq_proof = y
  safe_eq_proof
end
unless y&.length != 1
  safe_neq_proof = y
  safe_neq_proof
end
if y && y.is_a?(String)
  and_arm = y
  and_arm
end
if y.nil? || y.is_a?(String)
  or_arm = y
  or_arm
end
case y
when String
  case_string = y
  case_string
else
  case_non_string = y
  case_non_string
end

items = make_items
if items.last.is_a?(Integer)
  chain_value = items.last
  chain_value
  chain_second = items.last
  chain_second
end
if items.last.is_a?(Integer)
  items.size
  chain_after_invalidation = items.last
  chain_after_invalidation
end

case_subject = make_value
case case_subject
when Integer
  dynamic_case_arm = case_subject
  dynamic_case_arm
else
  dynamic_case_else = case_subject
  dynamic_case_else
end

case (written_subject = flag ? "w" : nil)
when String
  written_case_arm = written_subject
  written_case_arm
else
  written_case_else = written_subject
  written_case_else
end

case y
when /s/
  regexp_case_arm = y
  regexp_case_arm
end
case y
when nil
  nil_case_arm = y
  nil_case_arm
end

z = flag ? 1 : "s"
if z.is_a?(Integer)
  int_positive = z
  int_positive
else
  int_negative = z
  int_negative
end
if z.instance_of?(Integer)
  exact_positive = z
  exact_positive
else
  exact_negative = z
  exact_negative
end
if z.is_a?(Integer) && z == 1
  composed_and_arm = z
  composed_and_arm
end
if z.nil? || z.is_a?(String)
  composed_or_arm = z
  composed_or_arm
end
if (z.nil? ? z : z.is_a?(Integer))
  conditional_composed_arm = z
  conditional_composed_arm
end

bool_or_nil = flag ? false : nil
if bool_or_nil
  false_positive = bool_or_nil
  false_positive
else
  false_negative = bool_or_nil
  false_negative
end
if bool_or_nil&.to_s
  false_safe_nav_positive = bool_or_nil
  false_safe_nav_positive
end

case z
when Integer, String
  multi_condition_arm = z
  multi_condition_arm
else
  multi_condition_else = z
  multi_condition_else
end
unread_subject = make_value
case unread_subject
when Integer, foo
  unread_condition_arm = unread_subject
  unread_condition_arm
else
  unread_condition_else = unread_subject
  unread_condition_else
end

if x.nil?
  nil_arm = x
  nil_arm
else
  non_nil_arm = x
  non_nil_arm
end

paren_bare = flag ? "s" : nil
if (paren_bare)
  paren_bare_pos = paren_bare
  paren_bare_pos
else
  paren_bare_neg = paren_bare
  paren_bare_neg
end

safe_nil = flag ? "s" : nil
if safe_nil&.nil?
else
  safe_nil_falsey = safe_nil
  safe_nil_falsey
end
if safe_nil&.!
  safe_not_truthy = safe_nil
  safe_not_truthy
else
  safe_not_falsey = safe_nil
  safe_not_falsey
end

opwrite_isa = flag ? "s" : nil
if (opwrite_isa ||= nil).is_a?(String)
  opwrite_isa_pos = opwrite_isa
  opwrite_isa_pos
else
  opwrite_isa_neg = opwrite_isa
  opwrite_isa_neg
end
