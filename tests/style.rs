//! Checks the style of the output.

use cmarkfmt::{Bullet, Emphasis, Error, Formatter, LineEnding, Syntax, Wrap, format};

#[track_caller]
fn check(input: &str, expected: &str) {
    check_with(&Formatter::new(), input, expected);
}

#[track_caller]
fn check_with(formatter: &Formatter, input: &str, expected: &str) {
    assert_eq!(formatter.format(input).as_deref(), Ok(expected));
    assert_eq!(formatter.format(expected).as_deref(), Ok(expected));
}

mod blocks {
    use super::*;

    #[test]
    fn empty_documents() {
        check("", "");
        check(" \n\n\t\n", "");
    }

    #[test]
    fn headings() {
        check("A *b*\nc\n===\nD\n--\n", "# A _b_ c\n\n## D\n");
        check("#   A   ##\n### B\n#", "# A\n\n### B\n\n#\n");
        check("# A \\#\n\nB #\n===", "# A \\#\n\n# B \\#\n");
    }

    #[test]
    fn heading_with_hard_break_keeps_underline() {
        check("A  \nb\n=", "A\\\nb\n===\n");
    }

    #[test]
    fn heading_attributes() {
        check("# A   { #id  .c k=v }", "# A { #id .c k=v }\n");
        // The closing sequence makes the braces literal text.
        check("# A {#id} ##", "# A {#id} #\n");
    }

    #[test]
    fn block_quotes() {
        check(
            " >  a\nb\n>> c\n>>> d",
            "> a\n> b\n>\n> > c\n> >\n> > > d\n",
        );
        check("> - a\n>     - b", "> - a\n>   - b\n");
        check("> [!note]\n>a", "> [!NOTE]\n> a\n");
    }

    #[test]
    fn thematic_breaks() {
        check("a\n\n* * *\n\n___", "a\n\n---\n\n---\n");
        // At the start of a file, `---` can be front matter.
        check("---", "***\n");
        check("- ***\n- a\n  ***", "- ***\n- a\n  ***\n");
    }

    #[test]
    fn code() {
        check("~~~ rust  ignore\na\n~~~", "```rust  ignore\na\n```\n");
        check("~~~~\n```\n~~~~", "````\n```\n````\n");
        check("~~~ a`b\nc\n~~~", "~~~a`b\nc\n~~~\n");
        check("\ta\n\n\n\tb", "    a\n\n\n    b\n");
        check(
            "- a\n\n  ```\n  b  \n\n   c",
            "- a\n\n  ```\n  b  \n\n   c\n  ```\n",
        );
    }

    #[test]
    fn indented_code_after_list_gets_fence() {
        check("-    a\n\n    b", "- a\n\n```\nb\n```\n");
    }

    #[test]
    fn html() {
        let input = "<!-- a -->\n<!-- b -->\n# c\n\n<div>\n  <p>\n</div>\n\nd\n";
        check(input, input);
    }

    #[test]
    fn footnotes() {
        check(
            "a[^1]\n\n[^1]: b\n      c\n\n    - d\n[^2]: e",
            "a[^1]\n\n[^1]: b\n    c\n\n    - d\n[^2]: e\n",
        );
    }

    #[test]
    fn definition_lists() {
        let formatter = Formatter::new().syntax(Syntax::Extended);
        check_with(&formatter, "a\n:   b\n    c\n:   d", "a\n: b\n  c\n: d\n");
        check_with(&formatter, "a\n:\nb\n: c", "a\n:\nb\n: c\n");
        check_with(&formatter, "- [[a\n  b]]", "- [[a b]]\n");
    }
}

mod lists {
    use super::*;

    #[test]
    fn tight_and_loose() {
        check("* a\n* b\n    * c", "- a\n- b\n  - c\n");
        check("* a\n\n* b\n* c", "- a\n\n- b\n\n- c\n");
        check("* # a\n\n* # b", "- # a\n\n- # b\n");
        check("* > a\n  > b\n* c", "- > a\n  > b\n- c\n");
    }

    #[test]
    fn numbers() {
        check("3. a\n9. b\n1. c", "3. a\n4. b\n5. c\n");
        check("1. a\n1. b\n1. c", "1. a\n1. b\n1. c\n");
        check("9) a\n10) b\n\n    c", "9. a\n\n10. b\n\n    c\n");
        check("999999999. a\n1. b", "999999999. a\n999999999. b\n");
    }

    #[test]
    fn adjacent_lists_stay_separate() {
        check("- a\n* b\n+ c", "- a\n\n* b\n\n- c\n");
        check("1. a\n1) b", "1. a\n\n1) b\n");
    }

    /// The parser gives this item a range that starts before its marker.
    #[test]
    fn checkbox_after_definition_text() {
        let formatter = Formatter::new().syntax(Syntax::Extended).verify(true);
        let output = "x\n: 1\n  [a][]\n  - [ ] b\n";
        assert_eq!(
            formatter.format("x\n:1\n[a][]\n\t- [ ] b\n").as_deref(),
            Ok(output)
        );
    }

    #[test]
    fn tasks() {
        check("* [X] a\n* [ ] b\n  c", "- [x] a\n- [ ] b\n  c\n");
        check("- [x]", "- [x]\n");
    }

    #[test]
    fn empty_items() {
        check("-\n-\n- a", "-\n-\n- a\n");
        // `- - -` would be a thematic break.
        check("- *\n  -", "- *\n  -\n");
        check("+ + +", "- * -\n");
    }

    #[test]
    fn bullet_option() {
        let formatter = Formatter::new().bullet(Bullet::Plus);
        check_with(&formatter, "* a\n- b", "+ a\n\n- b\n");
    }
}

mod tables {
    use super::*;

    #[test]
    fn alignment() {
        check(
            "|a|bcde|c|d|\n|:--|---|:-:|--:|\n|1|2|3|",
            "| a   | bcde | c   | d   |\n| :-- | ---- | :-: | --: |\n| 1   | 2    | 3   |     |\n",
        );
    }

    #[test]
    fn wide_characters() {
        check(
            "|a|b|\n|-|-|\n|日本語|x|",
            "| a      | b   |\n| ------ | --- |\n| 日本語 | x   |\n",
        );
    }

    #[test]
    fn escaped_pipes() {
        check(
            "|a|b|\n|-|-|\n|`x\\|y`|[c](/u\\|v)|",
            "| a      | b          |\n| ------ | ---------- |\n| `x\\|y` | [c](/u\\|v) |\n",
        );
    }

    #[test]
    fn extra_cells_are_not_lost() {
        check(
            "|a|\n|-|\n|b|c|d\\|e|",
            "| a   |\n| --- |\n| b   | c | d\\|e |\n",
        );
    }

    #[test]
    fn in_containers() {
        check("> - |a|\n>   |-|", "> - | a   |\n>   | --- |\n");
    }
}

mod inlines {
    use super::*;

    #[test]
    fn emphasis() {
        check("*a* __b__ ***c***", "_a_ **b** _**c**_\n");
        check("a*b*c **_d_**", "a*b*c **_d_**\n");
        check("a***b***c", "a***b***c\n");
        let formatter = Formatter::new().emphasis(Emphasis::Asterisk);
        check_with(&formatter, "_a_ __b__", "*a* **b**\n");
    }

    #[test]
    fn literal_delimiters() {
        check("5 * 3 snake_case f(*args)", "5 * 3 snake_case f(*args)\n");
        // Near emphasis, a literal delimiter needs an escape.
        check("*a* f(*args)", "_a_ f(\\*args)\n");
    }

    #[test]
    fn urls_do_not_change() {
        let input = "https://a.b/*c*/d and *e*\n";
        check(input, input);
        check("*c* https://a.b/d", "_c_ https://a.b/d\n");
    }

    #[test]
    fn escapes_and_entities_do_not_change() {
        let input = "\\# a &copy; \\* &nbsp;b \\[c\\] [d][e] 1\\. \\\\\n";
        check(input, input);
    }

    #[test]
    fn code_spans() {
        check("``a`` `` `b` `` `a\nb`", "`a` `` `b` `` `a b`\n");
    }

    #[test]
    fn breaks() {
        check("a  \nb\\\nc   d\n   e", "a\\\nb\\\nc d\ne\n");
    }

    #[test]
    fn line_start_escapes() {
        check("a\n    # b\n    - c", "a\n\\# b\n\\- c\n");
        check("a\n    <div>", "a\n    <div>\n");
    }

    #[test]
    fn no_escapes_where_a_block_cannot_start() {
        let input = "# 1. a\n\n## - b\n\n- [ ] 2. c\n- [x] # d\n\n\
                     | -   | 1.  |\n| --- | --- |\n| #   | >   |\n";
        check(input, input);
    }

    #[test]
    fn text_does_not_become_a_link_definition() {
        check("[a]: ` | `", "[a]\\: `|`\n");
        check("[a]: b c", "[a]: b c\n");
        check("[a]: ` | `\n\n[a]: /u", "[a]\\: `|`\n\n[a]: /u\n");
        let formatter = Formatter::new().syntax(Syntax::CommonMark);
        check_with(&formatter, "[^1]: ` | `", "[^1]\\: `|`\n");
    }

    #[test]
    fn inline_links() {
        check(
            "[a]( <b> 'c' ) ![d](<e f> (g\"h)) [i]()",
            "[a](b \"c\") ![d](<e f> 'g\"h') [i]()\n",
        );
        check("[a](b(c)d) [e](<f)g>)", "[a](b(c)d) [e](<f)g>)\n");
        check("<https://a.b> <c@d.e>", "<https://a.b> <c@d.e>\n");
    }

    #[test]
    fn reference_links() {
        let input = "[*a* b] [*A*\nb][] [c][*a* b] ![*a* b]\n\n[*a* b]: /u\n";
        check(input, input);
    }

    #[test]
    fn math() {
        let input = "$a_b$ *x*\n\n$$\n  a * b\n$$\n";
        check(input, &input.replace("*x*", "_x_"));
    }
}

mod link_definitions {
    use super::*;

    #[test]
    fn stay_in_position() {
        check(
            "[a]\n\n[b]:  <u>  'T'\n[a]: v\n\n[c]\n\n[c]: w",
            "[a]\n\n[b]: u \"T\"\n[a]: v\n\n[c]\n\n[c]: w\n",
        );
        check("- a\n\n[b]: u", "- a\n\n[b]: u\n");
        check("> [a]: b", "> [a]: b\n");
    }

    #[test]
    fn duplicates_are_not_lost() {
        check(
            "[a]\n\n[a]: b\n[A]:   c 'd'\n[a]: e",
            "[a]\n\n[a]: b\n[A]: c \"d\"\n[a]: e\n",
        );
    }
}

mod files {
    use super::*;

    #[test]
    fn front_matter() {
        check("---\na:   b\n---\n# c", "---\na:   b\n---\n\n# c\n");
        check("+++\na = 1\n+++", "+++\na = 1\n+++\n");
        // This is not front matter in the middle of a document.
        check("a\n\n---\nb\n---", "a\n\n---\n\n## b\n");
    }

    #[test]
    fn line_endings() {
        check("a\r\n\r\n\r\nb\rc", "a\n\nb\nc\n");
        let auto = Formatter::new().line_ending(LineEnding::Auto);
        check_with(&auto, "a\r\n\nb", "a\r\n\r\nb\r\n");
        check_with(&auto, "a\n\r\nb", "a\n\nb\n");
        let crlf = Formatter::new().line_ending(LineEnding::CrLf);
        check_with(&crlf, "a", "a\r\n");
    }

    #[test]
    fn byte_order_mark_stays() {
        check("\u{feff}a\n=", "\u{feff}# a\n");
    }
}

mod wrapping {
    use super::*;

    #[test]
    fn width() {
        let formatter = Formatter::new().wrap(Wrap::Width(10));
        check_with(
            &formatter,
            "aaa bbb ccc\nddd eee\n\n> aaa bbb ccc\n\n# aaa bbb ccc ddd",
            "aaa bbb\nccc ddd\neee\n\n> aaa bbb\n> ccc\n\n# aaa bbb ccc ddd\n",
        );
        check_with(
            &formatter,
            "aaaa [b c d](/uuuuu) e",
            "aaaa [b c\nd](/uuuuu)\ne\n",
        );
    }

    #[test]
    fn width_does_not_make_new_blocks() {
        let formatter = Formatter::new().wrap(Wrap::Width(5));
        check_with(&formatter, "aaaa - b", "aaaa -\nb\n");
        check_with(&formatter, "aaaa 1. b", "aaaa 1.\nb\n");
        check_with(&formatter, "aaaa <!-- b --> c", "aaaa <!-- b -->\nc\n");
    }

    #[test]
    fn width_after_a_link() {
        let formatter = Formatter::new().wrap(Wrap::Width(10));
        check_with(&formatter, "[a](/u) bbb ccc", "[a](/u)\nbbb ccc\n");
        // A line break here would make a link definition.
        check_with(&formatter, "[a]: bbbbbb ccc", "[a]: bbbbbb ccc\n");
    }

    #[test]
    fn width_includes_escapes() {
        let formatter = Formatter::new().wrap(Wrap::Width(5));
        check_with(&formatter, "a\\\n2020. bb", "a\\\n2020.\nbb\n");
        check_with(&formatter, "*a* bb * cc", "_a_\nbb *\ncc\n");
        check_with(&formatter, "a\\\n1.\nbb", "a\\\n1.\nbb\n");
    }

    #[test]
    fn never() {
        let formatter = Formatter::new().wrap(Wrap::Never);
        check_with(&formatter, "a\nb  \nc\n\n- d\n  e", "a b\\\nc\n\n- d e\n");
    }
}

mod code_formatter {
    use super::*;

    #[test]
    fn formats_fenced_code() {
        let formatter = Formatter::new()
            .code_formatter(|language, code| (language == "x").then(|| code.trim().to_uppercase()));
        let output = formatter.format("- ~~~x y\n   a\n  ~~~\n\n```\nb\n```\n\n    c");
        assert_eq!(
            output.as_deref(),
            Ok("- ```x y\n  A\n  ```\n\n```\nb\n```\n\n    c\n")
        );
    }

    #[test]
    fn code_cannot_close_the_fence() {
        let formatter = Formatter::new().code_formatter(|_, _| Some("```\n# a".to_owned()));
        let output = formatter.format("```\nb\n```");
        assert_eq!(output.as_deref(), Ok("````\n```\n# a\n````\n"));
    }
}

mod limits {
    use super::*;

    #[test]
    fn deep_nesting_is_an_error() {
        for input in ["> ", "- ", "*a **a "] {
            // `> ` alone has no content, so add some.
            let input = input.repeat(50_000) + "a" + &"** *".repeat(50_000);
            match format(&input) {
                Ok(_) | Err(Error::NestingTooDeep { .. }) => {}
                Err(error) => panic!("{error}"),
            }
        }
        let quotes = "> ".repeat(200) + "a";
        assert!(matches!(format(&quotes), Err(Error::NestingTooDeep { .. })));
    }

    #[test]
    fn large_cell_does_not_multiply_the_output() {
        let input = format!(
            "|a|\n|-|\n|{}|\n{}",
            "b".repeat(100_000),
            "|c|\n".repeat(10_000)
        );
        assert!(format(&input).unwrap().len() < 2 * input.len());
    }
}
