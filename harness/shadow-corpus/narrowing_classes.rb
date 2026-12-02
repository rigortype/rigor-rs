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
