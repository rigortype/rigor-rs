class Rooted
  def a; puts 1; end
  def calls_b; b; end
end
module App
  class Rooted
    def shadow; puts 2; end
  end
end
