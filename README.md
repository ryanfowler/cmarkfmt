# cmarkfmt

[![Crates.io](https://img.shields.io/crates/v/cmarkfmt.svg)](https://crates.io/crates/cmarkfmt)

A safe, deterministic Markdown formatter. It is a Rust library and a command.

- **Complete:** The output keeps escapes, entities, HTML, unused link definitions, and table cells without a column.
- **Stable:** If you format the output again, it does not change.
- **Verifiable:** As an option, the formatter makes sure that the output has the same meaning as the input.

## Command

```sh
cargo install cmarkfmt --features cli --locked

cmarkfmt README.md             # Write the result to standard output.
cmarkfmt --write *.md          # Replace the files.
cmarkfmt --check *.md          # List the files that are not formatted.
cmarkfmt --write --verify *.md  # Verify the output, then replace the files.
cmarkfmt --wrap 80 < notes.md  # Fill the lines of paragraphs to 80 columns.
```

The exit status is 0 for success, 1 if `--check` finds a file that is not formatted, and 2 for an error. Use `--help` to see all options.

## Library

```rust
let output = cmarkfmt::format("Title\n===\n* It *needs* to be formatted.")?;
assert_eq!(output, "# Title\n\n- It _needs_ to be formatted.\n");
```

Use a `Formatter` to change the style:

```rust
use cmarkfmt::{Bullet, Emphasis, Formatter, Wrap};

let formatter = Formatter::new()
    .bullet(Bullet::Asterisk)
    .emphasis(Emphasis::Asterisk)
    .wrap(Wrap::Width(80))
    .code_formatter(|language, code| match language {
        "json" => format_json(code), // Returns `Option<String>`.
        _ => None,
    });
let output = formatter.format(input)?;
```

## Verification

With `Formatter::verify(true)` or `--verify`, the formatter parses its own output and compares the meaning with the input. If the meaning is different, it returns an error and no output. It also makes sure that the output is stable.

Verification is off by default, because formatting takes more than twice as long. The tests find no incorrect output for normal documents. Use verification if you cannot review the changes, or if the input is unusual or not trusted.

## Style

| Element            | Output                                                              |
| ------------------ | ------------------------------------------------------------------- |
| Heading            | `# Heading`. A heading with more than one line keeps its underline. |
| Emphasis           | `_text_` and `**text**`                                             |
| Bullet list        | `- item`. A list that directly follows another list uses `*`.       |
| Numbered list      | `1. item`. The numbers increase, unless the first two are equal.    |
| Code block         | A fence of backticks. Indented code stays indented.                 |
| Table              | Aligned columns                                                     |
| Thematic break     | `---`, or `***` where `---` has a different meaning                 |
| Line break         | `\` at the end of the line                                          |
| Link definition    | Stays in its position                                               |
| Front matter, HTML | No change                                                           |

## Syntax

The default is GitHub Flavored Markdown with front matter, heading attributes, and math. `Syntax::CommonMark` disables all extensions. `Syntax::Extended` adds definition lists, wikilinks, superscript, and subscript.

## Errors

- `NestingTooDeep`: The document has more than 100 levels of nested elements. This limit prevents stack overflow.
- `MeaningChanged`: Verification found that the output has a different meaning. This is a defect in the formatter, so please report it.
- `Unstable`: Verification found that the output changes each time that it is formatted again. This is also a defect.

## Tests

```sh
cargo test --all-features
```

The property tests compare the HTML of the input and the output for the CommonMark specification and for random documents. To test more random documents, set `CMARKFMT_SEED` and `CMARKFMT_RANDOM_DOCUMENTS`.
