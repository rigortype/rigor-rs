//! List a Rust file's items with their line spans, for harness/split/*.py.
//!
//! `rsitems FILE` prints one TSV row per top-level item and per item of a
//! top-level `impl` block:
//!
//! ```text
//! depth  kind  name  start_line  end_line  parent_start_line  vis  kw_line  brace_line  attr_spans
//! ```
//!
//! `depth` is 0 for a top-level item and 1 for an impl item (whose
//! `parent_start_line` is its impl's `start_line`). `start_line` includes the
//! item's outer attributes, doc comments among them; plain `//` comments are
//! not items, so the callers attribute them by gap. An impl's `name` is its
//! self type (`Typer<'i>`), or `Trait for Type`. `vis` is the item's written
//! visibility (`pub`, `pub(crate)`, …) or `-` when it has none. For an impl,
//! `kw_line` is the line of its `impl` keyword and `brace_line` the line of
//! the `{` that opens its body (so lines `start..kw_line` are its outer
//! attributes and docs); both are 0 for every other row. `attr_spans` is a
//! comma-separated list of the item's non-doc outer attribute line ranges
//! (`start-end`), or `-` when it has none.
//!
//! `rsitems FILE --literals` prints every literal that spans lines:
//!
//! ```text
//! start_line  start_col  end_line  end_col
//! ```
//!
//! Columns are 0-based, in chars. A doc comment is a literal to proc-macro2,
//! so a multi-line `/** … */` block shows up here too.
use syn::spanned::Spanned;
use syn::{ImplItem, Item};

fn lines(s: proc_macro2::Span) -> (usize, usize) {
    (s.start().line, s.end().line)
}

fn first_line(attrs: &[syn::Attribute], default: usize) -> usize {
    attrs
        .iter()
        .map(|a| a.span().start().line)
        .chain(std::iter::once(default))
        .min()
        .unwrap()
}

fn tokens(t: &impl quote::ToTokens) -> String {
    t.to_token_stream().to_string().replace(' ', "")
}

fn vis(v: &syn::Visibility) -> String {
    match v {
        syn::Visibility::Inherited => "-".into(),
        v => tokens(v),
    }
}

fn attr_spans(attrs: &[syn::Attribute]) -> String {
    let spans = attrs
        .iter()
        .filter(|a| !a.path().is_ident("doc"))
        .map(|a| {
            let span = a.span();
            format!("{}-{}", span.start().line, span.end().line)
        })
        .collect::<Vec<_>>();
    if spans.is_empty() {
        "-".into()
    } else {
        spans.join(",")
    }
}

fn item_vis(it: &Item) -> String {
    match it {
        Item::Fn(x) => vis(&x.vis),
        Item::Struct(x) => vis(&x.vis),
        Item::Enum(x) => vis(&x.vis),
        Item::Union(x) => vis(&x.vis),
        Item::Const(x) => vis(&x.vis),
        Item::Static(x) => vis(&x.vis),
        Item::Type(x) => vis(&x.vis),
        Item::Mod(x) => vis(&x.vis),
        Item::Trait(x) => vis(&x.vis),
        Item::Use(x) => vis(&x.vis),
        _ => "-".into(),
    }
}

fn describe(it: &Item) -> (&'static str, String, &[syn::Attribute]) {
    match it {
        Item::Fn(x) => ("fn", x.sig.ident.to_string(), &x.attrs),
        Item::Struct(x) => ("struct", x.ident.to_string(), &x.attrs),
        Item::Enum(x) => ("enum", x.ident.to_string(), &x.attrs),
        Item::Union(x) => ("union", x.ident.to_string(), &x.attrs),
        Item::Const(x) => ("const", x.ident.to_string(), &x.attrs),
        Item::Static(x) => ("static", x.ident.to_string(), &x.attrs),
        Item::Type(x) => ("type", x.ident.to_string(), &x.attrs),
        Item::Mod(x) => ("mod", x.ident.to_string(), &x.attrs),
        Item::Trait(x) => ("trait", x.ident.to_string(), &x.attrs),
        Item::Use(x) => ("use", "-".into(), &x.attrs),
        Item::Macro(x) => (
            "macro",
            x.ident.as_ref().map_or("-".into(), |i| i.to_string()),
            &x.attrs,
        ),
        Item::Impl(x) => {
            let name = match &x.trait_ {
                Some((_, path, _)) => format!("{} for {}", tokens(path), tokens(&x.self_ty)),
                None => tokens(&x.self_ty),
            };
            ("impl", name, &x.attrs)
        }
        _ => ("other", "-".into(), &[]),
    }
}

fn print_items(file: &syn::File) {
    for it in &file.items {
        let (kind, name, attrs) = describe(it);
        let (s, e) = lines(it.span());
        let s = first_line(attrs, s);
        let (kw, brace) = match it {
            Item::Impl(x) => (
                x.impl_token.span.start().line,
                x.brace_token.span.open().start().line,
            ),
            _ => (0, 0),
        };
        println!(
            "0\t{kind}\t{name}\t{s}\t{e}\t0\t{}\t{kw}\t{brace}\t{}",
            item_vis(it),
            attr_spans(attrs)
        );
        if let Item::Impl(imp) = it {
            for ii in &imp.items {
                let (kind, name, attrs, v) = match ii {
                    ImplItem::Fn(f) => ("fn", f.sig.ident.to_string(), &f.attrs[..], vis(&f.vis)),
                    ImplItem::Const(c) => ("const", c.ident.to_string(), &c.attrs[..], vis(&c.vis)),
                    ImplItem::Type(t) => ("type", t.ident.to_string(), &t.attrs[..], vis(&t.vis)),
                    _ => ("other", "-".into(), &[][..], "-".into()),
                };
                let (is, ie) = lines(ii.span());
                println!(
                    "1\t{kind}\t{name}\t{}\t{ie}\t{s}\t{v}\t0\t0\t{}",
                    first_line(attrs, is),
                    attr_spans(attrs)
                );
            }
        }
    }
}

fn print_literals(ts: proc_macro2::TokenStream) {
    for tt in ts {
        match tt {
            proc_macro2::TokenTree::Group(g) => print_literals(g.stream()),
            proc_macro2::TokenTree::Literal(l) => {
                let (a, b) = (l.span().start(), l.span().end());
                if a.line != b.line {
                    println!("{}\t{}\t{}\t{}", a.line, a.column, b.line, b.column);
                }
            }
            _ => {}
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: rsitems FILE [--literals]");
        std::process::exit(2);
    };
    let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    if args.get(1).map(String::as_str) == Some("--literals") {
        print_literals(src.parse().unwrap_or_else(|e| panic!("{path}: {e:?}")));
    } else {
        print_items(&syn::parse_file(&src).unwrap_or_else(|e| panic!("{path}: {e}")));
    }
}
