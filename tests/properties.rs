//! Checks the guarantees of the formatter on many documents.
//!
//! These tests compare the HTML of the input and the output. This does not use
//! the comparison in the formatter, so it can find defects in that comparison.

use cmarkfmt::{Bullet, Emphasis, Formatter, Syntax, Wrap};
use pulldown_cmark::{Options, Parser, html};

const SPEC: &str = include_str!("fixtures/commonmark-spec-0.31.2.txt");

/// The start of a problem description if the formatter returns an error.
const REFUSED: &str = "refused: ";

/// The number of threads for each test.
const THREADS: usize = 4;

/// Fragments that have a special meaning in Markdown.
#[rustfmt::skip]
const FRAGMENTS: &[&str] = &[
    "\n", "\n", "\n", "\n\n", "\n\n", "\n    ", "\n  ", "\n   ", "\n\t", " ", " ", "  \n", "\\\n",
    "a", "b c", "word", "1", "é", "日本", "\u{a0}", "*", "*", "**", "**", "_", "__", "~", "~~", "^",
    "`", "``", "```", "\n```\n", "\n~~~ x\n", "$", "$$", "- ", "* ", "+ ", "1. ", "2) ", "10. ",
    "- [ ] ", "- [x] ", "\n- ", "\n- ", "\n1. ", "\n2. ", "> ", "\n> ", "\n>", "# ", "\n## ", "#",
    "\n---\n", "\n===\n", "\n***\n", "---", "=", "|", " | ", "\n|a|b|\n|-|:-:|\n", "\n|-|-|\n",
    "\\", "\\|", "\\*", "&amp;", "&#10;", "&copy;", "<", ">", "<b>", "</b>", "<div>", "\n</div>\n",
    "<!--", "-->", "<!-- x -->", "<http://a.b>", "[", "]", "(", ")", "![", "](", "](/u)",
    "](</u v> \"t\")", "[a]", "[a][]", "[b][a]", "[c d]", "[c\nd]", "[e][c\n  d]", "[*c* d][]", "\n[c d]: /c\n", "\n[*c* d]: /d\n", "\n[a]: /u\n", "\n[a]: /dup 't'\n", "[^1]",
    "\n[^1]: ", "\n[^2]: ", "\n> [!NOTE]\n> ", "{#i .c}", "{", "}", ":", "\n: ", "!", "\"", "'",
    "[[a|b]]", "[[a]]", "https://x.y/_z_", ".", "+++", "%",
];

fn options(syntax: Syntax) -> Options {
    let mut options = Options::empty();
    if syntax != Syntax::CommonMark {
        options |= Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_HEADING_ATTRIBUTES
            | Options::ENABLE_MATH
            | Options::ENABLE_GFM;
    }
    if syntax == Syntax::Extended {
        options |= Options::ENABLE_DEFINITION_LIST
            | Options::ENABLE_WIKILINKS
            | Options::ENABLE_SUPERSCRIPT
            | Options::ENABLE_SUBSCRIPT;
    }
    options
}

/// Renders HTML in which the amount of whitespace has no effect.
fn to_html(text: &str, syntax: Syntax) -> String {
    let mut output = String::new();
    // The parser reads some elements differently without a final newline.
    let text = format!("{text}\n");
    html::push_html(&mut output, Parser::new_ext(&text, options(syntax)));
    // The formatter joins the lines of a wikilink.
    let mut output = output.replace("%0A", "%20");
    while output.contains("%20%20") {
        output = output.replace("%20%20", "%20");
    }
    // The parser keeps the prefix of a block quote in a multiline HTML comment.
    while output.contains("\n>") {
        output = output.replace("\n> ", "\n").replace("\n>", "\n");
    }
    let output = output
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let output = output.replace("> ", ">").replace(" <", "<");
    // A checkbox can be before or in the first paragraph of an item.
    let checkboxes = ["", " checked=\"\""]
        .map(|checked| format!("<input disabled=\"\" type=\"checkbox\"{checked}/>"));
    checkboxes.iter().fold(output, |output, checkbox| {
        ["<p>", "<h1>", "<h2>", "<dl><dt>"]
            .iter()
            .fold(output, |output, tag| {
                output.replace(&format!("{tag}{checkbox}"), &format!("{checkbox}{tag}"))
            })
    })
}

/// Returns a description of the problem if `input` breaks a guarantee.
fn problem(input: &str, formatter: &Formatter, syntax: Syntax) -> Option<String> {
    let output = match formatter.format(input) {
        Ok(output) => output,
        Err(error) => return Some(format!("{REFUSED}{error}: {input:?}")),
    };
    match formatter.format(&output) {
        Ok(second) if second == output => {}
        second => {
            return Some(format!(
                "not stable: {input:?}\n   1: {output:?}\n   2: {second:?}"
            ));
        }
    }
    let has_front_matter = |text: &str| text.starts_with("---") || text.starts_with("+++");
    if !has_front_matter(input) && to_html(input, syntax) != to_html(&output, syntax) {
        return Some(format!("different HTML: {input:?}\n   {output:?}"));
    }
    None
}

fn styles(syntax: Syntax) -> [Formatter; 3] {
    let formatter = Formatter::new().syntax(syntax);
    [
        formatter.clone(),
        formatter
            .clone()
            .wrap(Wrap::Width(8))
            .emphasis(Emphasis::Asterisk)
            .bullet(Bullet::Asterisk),
        formatter.wrap(Wrap::Never).bullet(Bullet::Plus),
    ]
}

/// Checks the formatter with and without verification.
///
/// Without verification, up to `max_problems` documents can have a problem.
/// With verification, the formatter can refuse the same number of documents,
/// but it must never return incorrect output.
#[track_caller]
fn check(inputs: impl Iterator<Item = String>, syntax: Syntax, max_problems: usize) {
    let inputs: Vec<String> = inputs.collect();
    assert!(!inputs.is_empty());
    for verify in [false, true] {
        let mut problems = problems(&inputs, syntax, verify);
        let is_permitted = |problem: &String| !verify || problem.starts_with(REFUSED);
        if problems.len() <= max_problems && problems.iter().all(is_permitted) {
            continue;
        }
        problems.sort_by_key(|problem| (is_permitted(problem), problem.len()));
        panic!(
            "{} of {} documents failed (verify: {verify}):\n{}",
            problems.len(),
            inputs.len(),
            problems[..problems.len().min(12)].join("\n")
        );
    }
}

fn problems(inputs: &[String], syntax: Syntax, verify: bool) -> Vec<String> {
    let styles = styles(syntax).map(|style| style.verify(verify));
    let find = |input: &String| {
        styles
            .iter()
            .find_map(|style| problem(input, style, syntax))
    };
    std::thread::scope(|scope| {
        let threads: Vec<_> = inputs
            .chunks(inputs.len().div_ceil(THREADS))
            .map(|inputs| scope.spawn(move || inputs.iter().filter_map(find).collect::<Vec<_>>()))
            .collect();
        threads
            .into_iter()
            .flat_map(|thread| thread.join().expect("the formatter must not panic"))
            .collect()
    })
}

fn spec_examples() -> impl Iterator<Item = String> {
    let fence = "`".repeat(32);
    let open = format!("\n{fence} example\n");
    SPEC.split(&open)
        .skip(1)
        .map(|example| {
            let end = example.find("\n.\n").map_or(0, |index| index + 1);
            example[..end].replace('→', "\t")
        })
        .collect::<Vec<_>>()
        .into_iter()
}

/// Generates documents. The same seed always gives the same documents.
fn random_documents(mut seed: u64, count: usize) -> impl Iterator<Item = String> {
    let mut random = move |limit: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as usize % limit
    };
    (0..count).map(move |_| {
        let len = 1 + random(14);
        (0..len)
            .map(|_| FRAGMENTS[random(FRAGMENTS.len())])
            .collect()
    })
}

fn random_count() -> usize {
    std::env::var("CMARKFMT_RANDOM_DOCUMENTS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(10_000)
}

fn seed() -> u64 {
    std::env::var("CMARKFMT_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
}

#[test]
fn spec_examples_commonmark() {
    assert_eq!(spec_examples().count(), 652);
    check(spec_examples(), Syntax::CommonMark, 0);
}

#[test]
fn spec_examples_gfm() {
    check(spec_examples(), Syntax::Gfm, 0);
}

#[test]
fn spec_examples_extended() {
    check(spec_examples(), Syntax::Extended, 0);
}

#[test]
fn complete_spec() {
    check([SPEC.to_owned()].into_iter(), Syntax::Gfm, 0);
}

#[test]
fn random_documents_commonmark() {
    check(
        random_documents(seed(), random_count()),
        Syntax::CommonMark,
        random_count() / 5000,
    );
}

#[test]
fn random_documents_gfm() {
    check(
        random_documents(seed(), random_count()),
        Syntax::Gfm,
        random_count() / 5000,
    );
}

#[test]
fn random_documents_extended() {
    check(
        random_documents(seed(), random_count()),
        Syntax::Extended,
        random_count() / 5000,
    );
}
