use super::*;
use super::runs::Run;

/// The text each span of KIND covers, in order.
fn covered(text: &str, kind: Kind) -> Vec<&str> {
    let mut spans: Vec<Span> = spans(text).spans.into_iter().filter(|s| s.kind == kind).collect();
    spans.sort_by_key(|s| (s.start, s.end));
    spans.iter().map(|s| &text[s.start..s.end]).collect()
}

/// The kinds of the run holding the first byte of NEEDLE in TEXT.
fn kinds_at(text: &str, needle: &str) -> Vec<Kind> {
    let at = text.find(needle).expect("needle");
    runs(&spans(text).spans).into_iter().find(|r| r.start <= at && at < r.end).map_or(vec![], |r| r.kinds)
}

#[test]
fn headings_and_their_markers() {
    let text = "# Title *em*\n\nSub\n---\n";
    assert_eq!(covered(text, Kind::Heading(1)), ["# Title *em*\n"]);
    assert_eq!(covered(text, Kind::Heading(2)), ["Sub\n---\n"]);
    assert_eq!(kinds_at(text, "# "), [Kind::Markup, Kind::Heading(1)]);
    assert_eq!(kinds_at(text, "em"), [Kind::Emphasis, Kind::Heading(1)]);
    assert_eq!(kinds_at(text, "*em"), [Kind::Markup, Kind::Emphasis, Kind::Heading(1)]);
    assert_eq!(kinds_at(text, "---"), [Kind::Markup, Kind::Heading(2)]);
}

#[test]
fn emphasis_strong_strike_and_code() {
    let text = "a **b** _c_ ~~d~~ `e` ``f`g``\n";
    assert_eq!(covered(text, Kind::Strong), ["**b**"]);
    assert_eq!(covered(text, Kind::Emphasis), ["_c_"]);
    assert_eq!(covered(text, Kind::Strike), ["~~d~~"]);
    assert_eq!(covered(text, Kind::Code), ["`e`", "``f`g``"]);
    assert_eq!(covered(text, Kind::Markup), ["**", "**", "_", "_", "~~", "~~", "`", "`", "``", "``"]);
}

#[test]
fn links_images_and_definitions() {
    let text = "[a](http://x) ![i](p.png) <http://y> [r][d] [no]\n\n[d]: /u\n";
    assert_eq!(covered(text, Kind::Link), ["[a](http://x)", "<http://y>", "[r][d]"]);
    assert_eq!(covered(text, Kind::Image), ["![i](p.png)"]);
    assert_eq!(covered(text, Kind::Url), ["](http://x)", "](p.png)", "][d]", "[d]: /u"]);
    // An undefined reference is text.
    assert_eq!(kinds_at(text, "[no]"), Vec::<Kind>::new());
}

#[test]
fn fenced_and_indented_code() {
    let text = "```rust title\nfn x() {}\n```\n\n    indented\n";
    // A fenced block to its closing fence's line break, so its band reaches
    // the window's edge there too; an indented one from its text.
    assert_eq!(covered(text, Kind::CodeBlock), ["```rust title\nfn x() {}\n```\n", "indented\n"]);
    assert_eq!(covered(text, Kind::Language), ["rust title"]);
    assert_eq!(kinds_at(text, "fn x"), [Kind::CodeBlock]);
    assert_eq!(kinds_at(text, "```\n\n"), [Kind::Markup, Kind::CodeBlock]);
    assert_eq!(kinds_at(text, "\n\n    indented"), [Kind::CodeBlock]);
    // Never past a line break the block already ends with, into the blank
    // line after a quote it is unclosed in; a CRLF whole.
    assert_eq!(covered("> ```\n> x\n\npara\n", Kind::CodeBlock), ["```\n> x\n"]);
    assert_eq!(covered("```\r\nx\r\n```\r\n", Kind::CodeBlock), ["```\r\nx\r\n```\r\n"]);
    // Unclosed, the block runs to the end, and nothing in it is Markdown.
    let open = "```\n# not a heading\n";
    assert_eq!(covered(open, Kind::Heading(1)), Vec::<&str>::new());
    assert_eq!(kinds_at(open, "# not"), [Kind::CodeBlock]);
    // The language is the language's, not markup.
    assert_eq!(kinds_at(text, "rust"), [Kind::Language, Kind::CodeBlock]);
    assert_eq!(kinds_at(text, "```rust"), [Kind::Markup, Kind::CodeBlock]);
}

#[test]
fn lists_tasks_and_quotes() {
    let text = "- a\n- [x] b\n10. c\n\n> q\n> > r\n";
    assert_eq!(covered(text, Kind::ListMarker), ["-", "-", "10."]);
    assert_eq!(covered(text, Kind::Task), ["[x]"]);
    assert_eq!(kinds_at(text, "q"), [Kind::Quote]);
    assert_eq!(kinds_at(text, "> >"), [Kind::Markup, Kind::Quote]);
    assert_eq!(kinds_at(text, "r\n"), [Kind::Quote]);
    // A `>` in quoted code is code, not a marker.
    let code = "> ```\n> > literal\n> ```\n";
    let second = code.find("> > literal").unwrap() + 2;
    let at = runs(&spans(code).spans).into_iter().find(|r| r.start <= second && second < r.end).unwrap();
    assert!(!at.kinds.contains(&Kind::Markup), "{:?}", at.kinds);
    assert_eq!(covered(code, Kind::Markup).iter().filter(|m| **m == ">").count(), 3);
}

#[test]
fn tables() {
    // GFM splits cells at every unescaped pipe, code spans included.
    let text = "| a | `b\\|c` |\n|---|:-:|\n| d | e |\n";
    assert_eq!(covered(text, Kind::TableHeader).len(), 1);
    assert_eq!(kinds_at(text, "a |"), [Kind::TableHeader, Kind::Table]);
    assert_eq!(kinds_at(text, "|---"), [Kind::Markup, Kind::Table]);
    assert_eq!(kinds_at(text, "| d"), [Kind::Markup, Kind::Table]);
    assert_eq!(kinds_at(text, "d |"), [Kind::Table]);
    // An escaped pipe is the cell's.
    let pipe = text.find("b\\|c").unwrap() + 2;
    let at_pipe = runs(&spans(text).spans).into_iter().find(|r| r.start <= pipe && pipe < r.end).unwrap();
    assert!(!at_pipe.kinds.contains(&Kind::Markup), "{:?}", at_pipe.kinds);
}

#[test]
fn runs_are_ascending_disjoint_and_joined() {
    let text = "# A **b _c_** d\n\n- `x` [y](z)\n";
    let runs = runs(&spans(text).spans);
    for pair in runs.windows(2) {
        assert!(pair[0].end <= pair[1].start, "{pair:?}");
        assert!(pair[0].end < pair[1].start || pair[0].kinds != pair[1].kinds, "{pair:?}");
    }
    assert!(runs.iter().all(|r| r.start < r.end && !r.kinds.is_empty()));
}

#[test]
fn restart_steps_back_a_block() {
    let text = "a\n\nb\n\nc\n";
    let parsed = spans(text);
    assert_eq!(parsed.tops, [0, 3, 6]);
    assert_eq!(restart(text, &parsed.tops, 7), 3);
    assert_eq!(restart(text, &parsed.tops, 4), 0);
    assert_eq!(restart(text, &parsed.tops, 0), 0);
    assert_eq!(restart("", &[], 5), 0);
}

/// What streaming relies on: text arriving at the end never changes the
/// runs before the restart point, so a reply refaced from there after each
/// chunk ends as if faced whole (link definitions aside, which the end of a
/// reply refaces whole for).
#[test]
fn appended_text_leaves_runs_before_restart() {
    let samples = [
        "# Plan\n\nSome *text* with `code`.\n\n1. one\n2. two\n\n10. ten\n\n```rust\nfn x() {}\n```\n\nTail **bold**\n",
        "| a | b |\n|---|---|\n| c | d |\n\nPara\n===\n\n> quote\ncontinued\n\n- item\n\n  more\n- next\n",
        "Text\n\n---\n\n<div>\nhtml\n</div>\n\n- [ ] task\n  - nested `x`\n\n~~~\nopen fence",
    ];
    for text in samples {
        let cuts: Vec<usize> = (0..=text.len()).filter(|&i| text.is_char_boundary(i)).collect();
        for (i, &cut) in cuts.iter().enumerate() {
            let old = spans(&text[..cut]);
            let old_runs = runs(&old.spans);
            // Every later end: a chunk of any length arriving at once.
            for &next in &cuts[i + 1..] {
                let new = spans(&text[..next]);
                let from = restart(&text[..next], &new.tops, cut);
                let clip = |runs: &[Run]| -> Vec<Run> {
                    runs.iter().filter(|r| r.start < from).map(|r| Run { end: r.end.min(from), ..r.clone() }).collect()
                };
                assert_eq!(clip(&old_runs), clip(&runs(&new.spans)), "appending {:?} after {:?}", &text[cut..next], &text[..cut]);
            }
        }
    }
}

#[test]
fn front_matter_ends_before_markdown_blocks() {
    let text = "---\r\nname: π\r\n# note\r\n[r]: /hidden\r\n...  \r\n# Real\n\n---\nSection\n---\n";
    let parsed = spans(text);
    let code = &parsed.codes[0];
    assert_eq!(code.language.as_deref(), Some("yaml"));
    assert_eq!(&text[code.body.clone()], "name: π\r\n# note\r\n[r]: /hidden\r\n");
    assert_eq!(parsed.body_start, text.find("# Real"));
    assert!(parsed.labels.is_empty());
    let headings: Vec<_> = blocks(text).into_iter().filter_map(|b| match b.kind {
        BlockKind::Heading(level) => Some((level, &text[b.range])), _ => None,
    }).collect();
    assert_eq!(headings, [(1, "# Real\n"), (2, "Section\n---\n")]);
    for ordinary in ["---\n\n# Real\n\n---\n", "---\n# Real\n", "Intro\n\n---\n# Real\n---\n"] {
        assert!(spans(ordinary).codes.is_empty());
        assert!(!covered(ordinary, Kind::Heading(1)).is_empty());
    }
}

#[test]
fn resumed_body_slice_does_not_acquire_front_matter() {
    let text = "Intro\n\n---\n# Real\n\nThree.\n\n---\nTail.\n";
    let end = text.find("Three").unwrap();
    let prefix = &text[..end];
    let start = restart(prefix, &spans(prefix).tops, end);
    assert!(blocks(&text[start..]).iter().any(|b| b.kind == BlockKind::Heading(1)));
}

#[test]
fn closing_front_matter_after_several_blocks_updates_the_index() {
    let mut text = "---\nname: test\n\n# Note\n\nMore.\n\nStill more.\n\nLast.\n".to_owned();
    let mut index = Index::default();
    let before = text.len();
    index.sync(before, &mut |r| text[r].to_owned());
    for (append, closed) in [("---\n", true), ("", false)] {
        let old_end = text.len();
        text.truncate(before);
        text.push_str(append);
        index.edit(before, old_end, append.len());
        let damaged = index.sync(text.len(), &mut |r| text[r].to_owned()).unwrap();
        assert_eq!(damaged.start, 0);
        assert_eq!(index.starts(), spans(&text).tops);
        assert_eq!(index.body_start(), if closed { text.len() } else { 0 });
    }
}

#[test]
fn blocks_name_structure() {
    let text = "# T\n\n```py\nx = 1\n```\n\n1. a\n   - b\n\n| h |\n|---|\n\n> q\n\n***\n";
    let blocks = blocks(text);
    let kinds: Vec<_> = blocks.iter().map(|b| (b.kind.clone(), &text[b.range.clone()], b.depth)).collect();
    assert_eq!(kinds[0], (BlockKind::Heading(1), "# T\n", 0));
    match &blocks[1].kind {
        BlockKind::Code { language, body, lines } => {
            assert_eq!(language.as_deref(), Some("py"));
            assert_eq!(&text[body.clone()], "x = 1\n");
            let line_texts: Vec<&str> = lines.iter().map(|r| &text[r.clone()]).collect();
            assert_eq!(line_texts, ["x = 1\n"]);
        }
        other => panic!("{other:?}"),
    }
    // A quoted code block with irregular quote prefixes keeps each line's content range.
    let quoted = "> ```elisp\n > (foo)\n>\n>(bar)\n> ```\n";
    let code = super::blocks(quoted).into_iter().find_map(|b| match b.kind {
        BlockKind::Code { lines, .. } => Some(lines),
        _ => None,
    }).expect("code block");
    let line_texts: Vec<&str> = code.iter().map(|r| &quoted[r.clone()]).collect();
    assert_eq!(line_texts, ["(foo)\n", "\n", "(bar)\n"]);
    assert!(matches!(blocks[2].kind, BlockKind::Item { ordered: true }));
    assert_eq!((blocks[3].kind.clone(), blocks[3].depth), (BlockKind::Item { ordered: false }, 1));
    assert_eq!(blocks[4].kind, BlockKind::Table);
    assert_eq!(blocks[5].kind, BlockKind::Quote);
    assert_eq!(blocks[6].kind, BlockKind::Rule);
}

#[test]
fn kind_names_and_indexes_agree() {
    for (i, kind) in Kind::ALL.iter().enumerate() {
        assert_eq!(kind.index(), i);
    }
    let names: std::collections::HashSet<_> = Kind::ALL.iter().map(|k| k.name()).collect();
    assert_eq!(names.len(), Kind::ALL.len());
}

/// Every character one column.
fn narrow(_: char) -> usize {
    1
}

fn no_refs(_: &str) -> bool {
    false
}

#[test]
fn grid_draws_a_table() {
    let drawn = grid("| a | bb |\n|---|---|\n| ccc | d |\n", 40, true, &no_refs, &narrow).expect("a table");
    assert_eq!(drawn.text, "+-----+----+\n| a   | bb |\n+-----+----+\n| ccc | d  |\n+-----+----+\n");
    let kinds_at = |needle: &str| {
        let at = drawn.text.find(needle).unwrap();
        drawn.runs.iter().find(|r| r.start <= at && at < r.end).map(|r| r.kinds.clone()).unwrap_or_default()
    };
    assert_eq!(kinds_at("+-"), [Kind::Markup, Kind::Table]);
    assert_eq!(kinds_at("a "), [Kind::TableHeader, Kind::Table]);
    assert_eq!(kinds_at("ccc"), [Kind::Table]);
    assert!(grid("no table", 40, true, &no_refs, &narrow).is_none());
}

#[test]
fn grid_wraps_cells_and_keeps_their_kinds() {
    let drawn = grid("| k | v |\n|---|---|\n| x | one `two` three |\n", 16, true, &no_refs, &narrow).expect("a table");
    for line in drawn.text.lines() {
        assert!(line.chars().count() <= 16, "{line:?} in\n{}", drawn.text);
    }
    assert!(drawn.text.contains("| one "), "{}", drawn.text);
    let at = drawn.text.find("two").unwrap();
    let run = drawn.runs.iter().find(|r| r.start <= at && at < r.end).unwrap();
    assert_eq!(run.kinds, [Kind::Code, Kind::Table]);
}

#[test]
fn grid_splits_wide_tables_into_panels() {
    let source = "| a | b | c | d | e | f |\n|---|---|---|---|---|---|\n| 1 | 2 | 3 | 4 | 5 | 6 |\n";
    let drawn = grid(source, 20, true, &no_refs, &narrow).expect("a table");
    // Each panel repeats the header row of its columns.
    assert!(drawn.text.contains("| a  |") && drawn.text.contains("| d  |"), "{}", drawn.text);
    assert!(drawn.text.lines().all(|l| l.chars().count() <= 20), "{}", drawn.text);
    assert!(drawn.text.contains("\n\n"), "{}", drawn.text);
}

#[test]
fn grid_wraps_wide_characters_within_the_width() {
    let wide = |c: char| if c == '中' { 2 } else { 1 };
    let drawn = grid("| a | b | c |\n|---|---|---|\n| x | y | abcdef abcde中 |\n", 20, true, &no_refs, &wide).expect("a table");
    for line in drawn.text.lines() {
        assert!(line.chars().map(wide).sum::<usize>() <= 20, "{line:?} in\n{}", drawn.text);
    }
}

#[test]
fn grid_cells_read_as_rendered() {
    let source = "| a | b |\n|---|---|\n| **bold** `code` | [label](file:///a/very/long/path/results.json) |\n";
    let drawn = grid(source, 80, true, &no_refs, &narrow).expect("a table");
    assert!(drawn.text.contains("| bold code | label |"), "{}", drawn.text);
    assert_eq!(drawn.natural_width, "| bold code | label |".len());
    let kinds_at = |needle: &str| {
        let at = drawn.text.find(needle).unwrap();
        drawn.runs.iter().find(|r| r.start <= at && at < r.end).map(|r| r.kinds.clone()).unwrap_or_default()
    };
    assert_eq!(kinds_at("bold"), [Kind::Strong, Kind::Table]);
    assert_eq!(kinds_at("code"), [Kind::Code, Kind::Table]);
    assert!(kinds_at("label").contains(&Kind::Link));
    // Mixed cell preserves empty links, autolinks, and images in descriptive mode
    // and keeps labelled links intact in literal mode, including inside strong/emphasis.
    let mixed = "| a |\n|---|\n| [a](x) [](y) <https://e.org> ![i](p) |\n";
    let desc = grid(mixed, 80, true, &no_refs, &narrow).expect("a table");
    assert!(desc.text.contains("| a [](y) <https://e.org> ![i](p) |"), "{}", desc.text);
    let lit = grid(mixed, 80, false, &no_refs, &narrow).expect("a table");
    assert!(lit.text.contains("| [a](x) [](y) <https://e.org> ![i](p) |"), "{}", lit.text);
    let strong = "| a |\n|---|\n| **[a](x)** **<https://ex.org>** **![alt](img)** |\n";
    let strong_lit = grid(strong, 80, false, &no_refs, &narrow).expect("a table");
    assert!(strong_lit.text.contains("| [a](x) <https://ex.org> ![alt](img) |"), "{}", strong_lit.text);
    let strong_desc = grid(strong, 80, true, &no_refs, &narrow).expect("a table");
    assert!(strong_desc.text.contains("| a <https://ex.org> ![alt](img) |"), "{}", strong_desc.text);
    // Reference link defined outside the table resolves via KNOWN.
    let ref_table = "| a |\n|---|\n| [cell][r] |\n";
    let ref_desc = grid(ref_table, 80, true, &|label| label == "r", &narrow).expect("a table");
    assert!(ref_desc.text.contains("| cell |"), "{}", ref_desc.text);
    let ref_lit = grid(ref_table, 80, false, &|label| label == "r", &narrow).expect("a table");
    assert!(ref_lit.text.contains("| [cell][r] |"), "{}", ref_lit.text);
}

#[test]
fn link_hide_preserves_boundaries_and_multiline_destinations() {
    let adjacent = "[a](x)[](y)";
    let hidden: Vec<&str> = spans(adjacent).link_hide.into_iter().map(|r| &adjacent[r]).collect();
    assert_eq!(hidden, ["[", "](x)"]);
    let escaped = r"[\*](url)";
    let hidden_escaped: Vec<&str> = spans(escaped).link_hide.into_iter().map(|r| &escaped[r]).collect();
    assert_eq!(hidden_escaped, ["[", "](url)"]);
    let multiline = "[a](\n url)\n";
    assert!(spans(multiline).link_hide.is_empty());
    let quoted_multiline = "> [a](\n> url)\n";
    assert!(spans(quoted_multiline).link_hide.is_empty());
    let quoted_label = "> [a\n> b](url)\n";
    let hidden_quoted: Vec<&str> = spans(quoted_label).link_hide.into_iter().map(|r| &quoted_label[r]).collect();
    assert_eq!(hidden_quoted, ["[", "](url)"]);
}

#[test]
fn grid_fills_ragged_rows() {
    let drawn = grid("| a | b |\n|---|---|\n| only |\n", 40, true, &no_refs, &narrow).expect("a table");
    assert!(drawn.text.contains("| only |    |"), "{}", drawn.text);
}

/// TEXT's characters START..END replaced by INSERT.
fn replace_chars(text: &mut String, start: usize, end: usize, insert: &str) {
    let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(i, _)| i);
    let (a, b) = (byte(start), byte(end));
    text.replace_range(a..b, insert);
}

/// An index followed through edits keeps the block starts a fresh read of
/// the text finds, edits that join, split, open and close blocks included.
#[test]
fn index_follows_edits() {
    let mut text = String::from(
        "# Título\n\nSome *text* — `code`.\n\n1. one\n2. two\n\n```rust\nfn x() {}\n```\n\n| a | b |\n|---|---|\n| c | d |\n\n> quote\n> more\n\nTail ü\n",
    );
    let snippets = ["\n", "\n\n", "```", "```\n", "- ", "1. ", "> ", "# ", "===\n", "---\n", "    ", "*", "`", "|", "x", "é", "[r]: /u\n"];
    let mut index = Index::default();
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let mut next = |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % (m.max(1) as u64)).unwrap_or(0)
    };
    for i in 0..1500 {
        let len = text.chars().count();
        let current = text.clone();
        index.sync(len, &mut |r| current.chars().skip(r.start).take(r.end - r.start).collect());
        let start = next(len + 1);
        let (end, insert) = if next(3) == 0 { ((start + 1 + next(12)).min(len), "") } else { (start, snippets[next(snippets.len())]) };
        replace_chars(&mut text, start, end, insert);
        index.edit(start, end, insert.chars().count());
        let len = text.chars().count();
        let current = text.clone();
        index.sync(len, &mut |r| current.chars().skip(r.start).take(r.end - r.start).collect());
        let mut fresh = Index::default();
        fresh.sync(len, &mut |r| current.chars().skip(r.start).take(r.end - r.start).collect());
        assert_eq!(index.starts(), fresh.starts(), "edit {i}: {start}..{end} -> {insert:?} in\n{text}");
    }
}

#[test]
fn index_blocks_hold_a_region() {
    let text = "a\n\nb\n\nc\n";
    let mut index = Index::default();
    index.sync(text.len(), &mut |r| text[r].to_owned());
    assert_eq!(index.blocks(4, 4), 3..6);
    assert_eq!(index.blocks(0, 4), 0..6);
    assert_eq!(index.blocks(6, 8), 6..8);
}

/// A definition deleted takes its label with it, and a change of what is
/// defined asks for the whole document to be faced again.
#[test]
fn index_follows_definitions() {
    let mut text = String::from("[go][r]\n\nOther.\n\n[r]: /u\n");
    let mut index = Index::default();
    let read = |t: &String| { let t = t.clone(); move |r: std::ops::Range<usize>| t[r].to_owned() };
    index.sync(text.len(), &mut read(&text));
    assert!(index.defines("r"));
    let start = text.find("[r]:").unwrap();
    let end = text.len();
    text.truncate(start);
    index.edit(start, end, 0);
    assert_eq!(index.sync(text.len(), &mut read(&text)), Some(0..text.len()));
    assert!(!index.defines("r"));
    // An edit elsewhere keeps what is defined, and its span local.
    let mut text = String::from("[r]: /u\n\nOne.\n\nTwo.\n\nThree.\n");
    let mut index = Index::default();
    index.sync(text.len(), &mut read(&text));
    let at = text.find("Three").unwrap();
    text.insert(at, 'x');
    index.edit(at, at, 1);
    let span = index.sync(text.len(), &mut read(&text)).unwrap();
    assert!(span.start > 0 && index.defines("r"), "{span:?}");
}

/// A reference in a slice resolves against labels defined elsewhere.
#[test]
fn references_resolve_outside_the_slice() {
    let text = "[go][r]\n\nOther.\n\n[R]:  https://example.org/r\n";
    let mut index = Index::default();
    index.sync(text.len(), &mut |r| text[r].to_owned());
    assert!(index.defines("r"));
    let parsed = spans_with("[go][r]\n", false, &|label| index.defines(label));
    assert_eq!(parsed.links.len(), 1, "{:?}", parsed.links);
    assert!(spans("[go][r]\n").links.is_empty());
}

/// A label defined twice stays defined when its first definition goes, and
/// definitions read past an edit's span are not counted twice.
#[test]
fn index_keeps_repeated_definitions_once() {
    let mut text = String::from("[r]: /one\n\nA.\n\nB.\n\nC.\n\nD.\n\n[r]: /two\n\nE.\n");
    let mut index = Index::default();
    let read = |t: &String| { let t = t.clone(); move |r: std::ops::Range<usize>| t[r].to_owned() };
    index.sync(text.len(), &mut read(&text));
    let end = text.find("\n\nA.").unwrap() + 2;
    text.replace_range(0..end, "");
    index.edit(0, end, 0);
    index.sync(text.len(), &mut read(&text));
    assert!(index.defines("r"));
    for _ in 0..5 {
        let at = text.find("C.").unwrap();
        text.insert(at, 'x');
        index.edit(at, at, 1);
        index.sync(text.len(), &mut read(&text));
    }
    let mut fresh = Index::default();
    fresh.sync(text.len(), &mut read(&text));
    assert_eq!(index.defs(), fresh.defs());
}
