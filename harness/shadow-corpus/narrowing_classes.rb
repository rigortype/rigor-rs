class Animal
end
class Dog < Animal
end

x = make_value
if x.is_a?(Animal)
  animal_arm = x
  animal_arm
else
  animal_else = x
  animal_else
end
if x.instance_of?(Animal)
  exact_animal = x
  exact_animal
end
case x
when Dog
  dog_arm = x
  dog_arm
else
  dog_else = x
  dog_else
end
if Animal === x
  caseeq_animal = x
  caseeq_animal
end

rewritten = make_value
if rewritten.is_a?(Animal)
  rewritten = rewritten
end
after_rewritten = rewritten
after_rewritten

cond_written = make_value
case cond_written
when String
  cw_string = cond_written
  cw_string
when (cond_written = nil)
  cw_write = cond_written
  cw_write
else
  cw_else = cond_written
  cw_else
end
cw_after = cond_written
cw_after

paren_subject = make_value
if paren_subject.is_a?((String))
  paren_isa = paren_subject
  paren_isa
else
  paren_isa_else = paren_subject
  paren_isa_else
end
case paren_subject
when (String)
  paren_when = paren_subject
  paren_when
else
  paren_when_else = paren_subject
  paren_when_else
end
if (String) === paren_subject
  paren_caseeq = paren_subject
  paren_caseeq
end

paren_receiver = make_value
if (paren_receiver).nil?
  pr_nil = paren_receiver
  pr_nil
else
  pr_nil_else = paren_receiver
  pr_nil_else
end
if (paren_receiver).is_a?(String)
  pr_isa = paren_receiver
  pr_isa
end
if String === (paren_receiver)
  pr_caseeq = paren_receiver
  pr_caseeq
end
case (paren_receiver)
when String
  pr_case_subject = paren_receiver
  pr_case_subject
end

class RegexpConvertible
  def to_str
    "s"
  end
end
convertible = flag ? RegexpConvertible.new : 1
case convertible
when /a/
  convertible_regexp = convertible
  convertible_regexp
else
  convertible_regexp_else = convertible
  convertible_regexp_else
end
