use super::*;

/// Stage 2a/2c — the BLOCK-FREE return slot. `String#split` and `Dir.glob`
/// each declare a block overload whose return DIVERGES from the block-free
/// one (`-> self` / `-> nil` vs `-> Array[String]`), so the flat
/// all-overloads-agree slot collapses to `None`; the block-free slot answers
/// `Array` for exactly those.
#[test]
fn block_free_return_answers_where_the_flat_slot_collapses() {
    let idx = CoreData::load();
    if !idx.knows_class("String") || !idx.knows_class("Dir") {
        return;
    }
    // Instance side (probe c08b's chain root).
    assert_eq!(idx.method_return("String", "split"), None);
    assert_eq!(idx.method_return_block_free("String", "split"), Some("Array"));
    // Singleton side (probe c02's chain root).
    assert_eq!(idx.singleton_method_return("Dir", "glob"), None);
    assert_eq!(idx.singleton_method_return_block_free("Dir", "glob"), Some("Array"));
}

/// The slot is EMPTY for a method with no block overload — the flat return
/// is the only answer there, so the new path adds nothing and cannot change
/// an existing result. `Dir.[]` (probe c01's root, single overload) and
/// `String#upcase` are the controls.
#[test]
fn block_free_return_is_absent_without_a_block_overload() {
    let idx = CoreData::load();
    if !idx.knows_class("String") || !idx.knows_class("Dir") {
        return;
    }
    assert_eq!(idx.singleton_method_return("Dir", "[]"), Some("Array"));
    assert_eq!(idx.singleton_method_return_block_free("Dir", "[]"), None);
    assert_eq!(idx.method_return("String", "upcase"), Some("String"));
    assert_eq!(idx.method_return_block_free("String", "upcase"), None);
    // An unknown class / method declines on both sides.
    assert_eq!(idx.method_return_block_free("NoSuchClassZZZ", "split"), None);
    assert_eq!(idx.method_return_block_free("String", "spilt"), None);
    assert_eq!(idx.singleton_method_return_block_free("NoSuchClassZZZ", "glob"), None);
}

/// The DECLINE control: block-free overloads that DISAGREE on the return
/// leave the slot empty, exactly like the flat slot's all-overloads-agree
/// collapse — we never pick one of two divergent block-free returns. The
/// agreeing twin on the same class is the positive control.
#[test]
fn divergent_block_free_overloads_decline() {
    let dir = std::env::temp_dir().join("rigor_block_free_decline_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("z.rbs"),
        concat!(
            "class ZzBlockFree\n",
            // Two block-free overloads that DISAGREE (String vs Integer) plus
            // a block overload: must decline.
            "  def diverge: (String) -> String\n",
            "             | (Integer) -> Integer\n",
            "             | (String) { (String) -> void } -> nil\n",
            // Two block-free overloads that AGREE plus a block overload whose
            // return diverges: the slot answers, the flat slot does not.
            "  def agree: (String) -> Array[String]\n",
            "           | (Integer) -> Array[String]\n",
            "           | (String) { (String) -> void } -> nil\n",
            // A non-concrete block-free return declines.
            "  def void_ret: (String) -> void\n",
            "              | (String) { (String) -> void } -> nil\n",
            "  def self.sdiverge: (String) -> String\n",
            "                   | (Integer) -> Integer\n",
            "                   | (String) { (String) -> void } -> nil\n",
            "  def self.sagree: (String) -> Array[String]\n",
            "                 | (Integer) -> Array[String]\n",
            "                 | (String) { (String) -> void } -> nil\n",
            "end\n",
        ),
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));
    // Flat slot collapses for every one of them (a block overload diverges).
    assert_eq!(idx.method_return("ZzBlockFree", "diverge"), None);
    assert_eq!(idx.method_return("ZzBlockFree", "agree"), None);
    assert_eq!(idx.singleton_method_return("ZzBlockFree", "sdiverge"), None);
    assert_eq!(idx.singleton_method_return("ZzBlockFree", "sagree"), None);
    // The block-free slot answers ONLY where the block-free overloads agree.
    assert_eq!(idx.method_return_block_free("ZzBlockFree", "diverge"), None);
    assert_eq!(idx.method_return_block_free("ZzBlockFree", "agree"), Some("Array"));
    assert_eq!(idx.method_return_block_free("ZzBlockFree", "void_ret"), None);
    assert_eq!(idx.singleton_method_return_block_free("ZzBlockFree", "sdiverge"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("ZzBlockFree", "sagree"),
        Some("Array")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// rigor-rs#1337: the qualified singleton block-free lookup follows singleton
/// aliases — core `Dir.foreach` (`alias self.foreach self.each_child`) and a
/// project `alias self.sya self.sy`, including chained, inherited and
/// self-over-inherited aliases. Alias targets resolve in the declaring entry's
/// context (an ancestor's alias does not rebind to a descendant override), and
/// a cycle or unknown target declines without recursing forever.
#[test]
fn singleton_block_free_follows_aliases() {
    let idx = CoreData::load();
    if !idx.knows_class("Dir") {
        return;
    }
    // Core singleton alias: `Dir.foreach` is `alias self.foreach self.each_child`.
    assert_eq!(idx.singleton_method_return("Dir", "foreach"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("Dir", "foreach"),
        Some("Enumerator")
    );
    assert_eq!(
        idx.singleton_method_return_block_free("Dir", "each_child"),
        Some("Enumerator")
    );
    // Must-still-fire controls: a direct block-free return answers, while a
    // method with no divergent block overload leaves the block-free slot empty
    // and an unknown method stays silent.
    assert_eq!(
        idx.singleton_method_return_block_free("Dir", "glob"),
        Some("Array")
    );
    assert_eq!(idx.singleton_method_return_block_free("Dir", "[]"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("Dir", "nope_alias_ctrl"),
        None
    );

    let dir = std::env::temp_dir().join("rigor_singleton_alias_block_free_test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("a.rbs"),
        concat!(
            "class ZzAliasBase\n",
            "  def self.sy: (String) -> Integer\n",
            "               | (String) { (String) -> void } -> nil\n",
            "  alias self.sya self.sy\n",
            "end\n",
            "class ZzAliasChild < ZzAliasBase\n",
            "  alias self.syb self.sya\n",
            "  alias self.sy self.sy\n",
            "end\n",
            "class ZzAliasOverride < ZzAliasBase\n",
            "  def self.sy: (String) -> String\n",
            "               | (String) { (String) -> void } -> nil\n",
            "end\n",
            "class ZzAliasCycle\n",
            "  alias self.p self.q\n",
            "  alias self.q self.p\n",
            "end\n",
            "class ZzAliasMissing\n",
            "  alias self.p self.nope_target\n",
            "end\n",
            "class ZzAliasControl\n",
            "  def self.plain: () -> Integer\n",
            "  def self.bf: (String) -> Integer\n",
            "             | (String) { (String) -> void } -> nil\n",
            "end\n",
        ),
    )
    .unwrap();
    let idx = CoreData::load_for_project(&[], std::slice::from_ref(&dir));

    // Flat slot collapses for every block-free target here; the alias resolves
    // through the block-free slot.
    assert_eq!(idx.singleton_method_return("ZzAliasBase", "sya"), None);
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasBase", "sya"),
        Some("Integer")
    );
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasChild", "sya"),
        Some("Integer")
    );
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasChild", "syb"),
        Some("Integer")
    );
    // `alias self.sy self.sy` on the child resolves to the inherited original.
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasChild", "sy"),
        Some("Integer")
    );
    // An ancestor's alias binds in the ancestor's context, not to the child's
    // override of the target.
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasOverride", "sya"),
        Some("Integer")
    );
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasOverride", "sy"),
        Some("String")
    );
    // Cycle and unknown alias targets decline (and must not overflow).
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasCycle", "p"),
        None
    );
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasMissing", "p"),
        None
    );
    // Controls: direct block-free target answers; a plain method's flat return
    // still resolves; the block-free slot stays empty for it; unknown method
    // declines.
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasControl", "bf"),
        Some("Integer")
    );
    assert_eq!(
        idx.singleton_method_return("ZzAliasControl", "plain"),
        Some("Integer")
    );
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasControl", "plain"),
        None
    );
    assert_eq!(
        idx.singleton_method_return_block_free("ZzAliasControl", "nope"),
        None
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stage 2b — TOP-LEVEL RBS object-constant declarations are ingested, and
/// only the ones whose declared type is a bare class instance.
#[test]
fn rbs_object_constants_are_ingested() {
    let idx = CoreData::load();
    if !idx.knows_class("String") {
        return;
    }
    // `type_name_str` yields the LEAF name, the same short key every other
    // class table uses — `RBS::Unnamed::ENVClass` is registered as
    // `ENVClass` there, and that is what resolves `keys`.
    assert_eq!(idx.object_constant_class("ENV"), Some("ENVClass"));
    // A generic application keeps its constructor name (the same erasure
    // every other return slot performs).
    assert_eq!(idx.object_constant_class("ARGV"), Some("Array"));
    assert_eq!(idx.object_constant_class("STDOUT"), Some("IO"));
    // `CROSS_COMPILING: true?` is not a bare class instance ⇒ not recorded.
    assert_eq!(idx.object_constant_class("CROSS_COMPILING"), None);
    assert_eq!(idx.object_constant_class("NoSuchConstantZZZ"), None);
    // And the declared class resolves so `ENV.keys` can type (probe c03).
    assert_eq!(idx.method_return("ENVClass", "keys"), Some("Array"));
}

/// rigor-rs#907 — the overload substrate retains exactly the three facts the
/// constant-receiver dispatcher instantiates: class type-parameter names, the
/// overload's own return tree, and the `%a{implicitly-returns-nil}` bit.
#[test]
fn overloads_retain_generic_returns_and_optimistic_bits() {
    let idx = CoreData::load();
    if !idx.knows_class("Array") {
        return;
    }
    assert_eq!(idx.class_type_param_names("Array"), Some(&["E"][..]));
    assert_eq!(idx.class_type_param_names("Hash"), Some(&["K", "V"][..]));

    let first = idx.method_overloads("Array", "first").expect("Array#first");
    assert!(first[0].implicitly_returns_nil);
    assert_eq!(first[0].return_type, RetainedParamType::Variable("E"));
    assert!(!first[1].implicitly_returns_nil);

    let values_at = idx
        .method_overloads("ENVClass", "values_at")
        .expect("ENVClass#values_at");
    match &values_at[0].return_type {
        RetainedParamType::ClassInstance(name, args) => {
            assert_eq!(*name, "Array");
            assert!(
                matches!(args.first(), Some(RetainedParamType::Optional(inner))
                    if matches!(inner.as_ref(), RetainedParamType::ClassInstance("String", _))),
                "got {args:?}"
            );
        }
        other => panic!("expected Array return, got {other:?}"),
    }
    assert!(!values_at[0].implicitly_returns_nil);
}
