//! Issue #3807 — whether a call on a narrowed root is a repeatable read that
//! leaves the root's method-chain facts true (`ChainReadStability.stable_read?`).
//!
//! A call survives only on positive proof: a plain read (no arguments, block
//! or `&.`), a single nominal receiver class with no project refinement of the
//! name, and either every overload of its RBS declaration carries `%a{pure}`,
//! a core reader the object-effects table and effect catalogue both clear and
//! the project does not answer, or a project reader whose one `def` is a bare
//! instance-variable read with no parameters.

use rigor_parse::chain_read_tables::{CORE_READERS, POSITIONED_CARRIERS};
use rigor_parse::{LoweredAst, Node, NodeId};
use rigor_types::{Interner, Type};

use crate::{Scope, Typer};

/// Whether `call_node`, a call on a stable root, is proven a repeatable read.
pub(crate) fn stable_read(
    ast: &LoweredAst,
    typer: &Typer<'_>,
    call_node: NodeId,
    scope: &Scope,
    interner: &mut Interner,
) -> bool {
    let Node::Call {
        receiver: Some(receiver),
        method,
        args,
        block_body,
        block_span,
        safe_nav,
        ..
    } = ast.get(call_node)
    else {
        return false;
    };
    if !args.is_empty() || block_span.is_some() || !block_body.is_empty() || *safe_nav {
        return false;
    }
    let receiver = *receiver;
    let method = method.clone();
    let receiver_type = crate::narrowing::type_of_in_scope(ast, typer, receiver, scope, interner);
    let Type::Nominal { class, .. } = interner.get(receiver_type) else {
        return false;
    };
    let class = *class;
    let Some(class_name) = typer
        .index
        .class_name_for_id(class)
        .or_else(|| typer.source.class_name_for_id(class))
    else {
        return false;
    };
    let class_name = class_name.to_string();
    if typer.source.refinement_defines(&method) {
        return false;
    }
    if typer.index.method_all_overloads_pure(&class_name, &method) {
        return true;
    }
    if typer.source.project_defines_instance_on_chain(&class_name, &method) {
        return project_reader(typer_source(typer), &class_name, &method);
    }
    let Some((_, _, owner)) = CORE_READERS
        .iter()
        .find(|(klass, selector, _)| *klass == class_name && *selector == method)
    else {
        return false;
    };
    if *owner == "Enumerable" && !POSITIONED_CARRIERS.contains(&class_name.as_str()) {
        return false;
    }
    !project_answers(typer, &class_name, &method, owner)
}

fn typer_source<'a>(typer: &'a Typer<'_>) -> &'a crate::SourceIndex {
    &typer.source
}

/// Whether the project answers the core reader `class#name` itself: a project
/// reopening of the class defines the name or `each`, or a project subclass
/// defines either.
fn project_answers(typer: &Typer<'_>, class_name: &str, name: &str, owner: &str) -> bool {
    let source = &typer.source;
    let names: Vec<&str> = if owner == "Enumerable" { vec![name, "each"] } else { vec![name] };
    if owner == "Enumerable" && source.project_defines_instance_on_chain(class_name, "each") {
        return true;
    }
    names
        .iter()
        .any(|candidate| source.project_subclass_defines(class_name, candidate))
}

/// Whether the one `def` every instance of the class runs for `name` is a
/// parameterless `def` whose whole body is one instance-variable read.
fn project_reader(source: &crate::SourceIndex, class_name: &str, method: &str) -> bool {
    if source.project_subclass_defines(class_name, method)
        || !source.project_class_is_plain(class_name)
        || !source.project_reader_sole_def(class_name, method)
    {
        return false;
    }
    true
}
