use super::*;

/// rigor-rs#286: load a project `sig/` holding one attribute-heavy class.
fn load(tag: &str, src: &str) -> (CoreData, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rigor_attr_member_type_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("attrs.rbs"), src).unwrap();
    (CoreData::load_for_project(&[], std::slice::from_ref(&dir)), dir)
}

/// RBS attribute members are real method definitions: a reader types its
/// return, a writer types its parameter and return, and an accessor types both.
#[test]
fn project_attr_members_type_readers_and_writers() {
    let (idx, dir) = load(
        "plain",
        "class Plain\n  attr_reader r: String\n  attr_writer w: Integer\n  attr_accessor a: String?\nend\n",
    );

    assert_eq!(idx.method_return("Plain", "r"), Some("String"));
    assert_eq!(idx.method_arity("Plain", "r"), Some((0, Some(0))));

    assert_eq!(idx.method_return("Plain", "w="), Some("Integer"));
    assert_eq!(idx.method_arity("Plain", "w="), Some((1, Some(1))));
    let writer = idx.method_overloads("Plain", "w=").expect("Plain#w= overload");
    assert_eq!(writer.len(), 1);
    assert_eq!(writer[0].required_positional_names, vec![Some("w")]);
    assert_eq!(
        writer[0].required_positionals,
        vec![RetainedParamType::ClassInstance("Integer", vec![])]
    );
    assert_eq!(writer[0].return_form, "Integer");

    assert_eq!(idx.method_return_nilable("Plain", "a"), Some(("String", true)));
    assert_eq!(idx.method_return_nilable("Plain", "a="), Some(("String", true)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `attr_reader self.x` is a singleton method definition with the declared type.
#[test]
fn project_singleton_attr_member_types_the_class_method() {
    let (idx, dir) = load(
        "singleton",
        "class Plain\n  attr_reader self.k: Integer\nend\n",
    );

    assert_eq!(idx.singleton_method_return("Plain", "k"), Some("Integer"));
    assert!(idx.singleton_method_overloads("Plain", "k").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An attribute whose type does not resolve declines exactly like a `def`
/// return would: the generated method exists, but no concrete return is typed.
#[test]
fn project_attr_member_with_missing_type_declines() {
    let (idx, dir) = load(
        "missing",
        "class Plain\n  attr_reader missing: Undeclared\n  def dm: () -> Undeclared\nend\n",
    );

    assert!(idx.class_has_method("Plain", "missing"));
    assert_eq!(
        idx.receiver_method_return("Plain", "missing"),
        idx.receiver_method_return("Plain", "dm")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
