//! Claude transcripts read in pages, in the file's order: the end first,
//! holes filled from either side, seams told.  Every log here is made by
//! the test, in Claude Code's line shapes.

use std::path::{Path, PathBuf};

use romacs_vm::agent_log::{Budget, Direction, Error, Item, Log, Page, SeamKind, Transcript};
use serde_json::{Value, json};

const WIDE: Budget = Budget { lines: usize::MAX / 4, bytes: u64::MAX / 8, scan: u64::MAX / 8 };
/// One row a page, as far as pairs and seams allow, every line whole.
const ROW: Budget = Budget { lines: 1, bytes: 1, scan: 4096 };
/// How `items` writes the seams and a large record's row.
const EARLIER: &str = "<earlier>";
const SUMMARIZED: &str = "<summarized>";
const LARGE: &str = "<large>";
/// The caller's token for a transcript's hole: the largest fixnum, which
/// the crate hands back as it was given.
const TOKEN: u64 = (1 << 61) - 1;
const MIB: usize = 1 << 20;
/// Bytes of a record that is a large row, whatever the budget, and that no
/// fill reads past (`Budget::cap`'s floor): framed across fills.
#[expect(clippy::cast_possible_truncation, reason = "tests run on 64-bit hosts")]
const OVER: usize = (Transcript::LARGE + Transcript::HEAD) as usize + (64 << 10);

fn line(kind: &str, uuid: &str, parent: Option<&str>, message: &Value) -> Value {
    json!({"type": kind, "uuid": uuid, "parentUuid": parent, "isSidechain": false,
           "sessionId": "s", "timestamp": "2026-12-01T10:00:00.000Z", "message": message})
}

fn prompt(uuid: &str, parent: Option<&str>) -> Value {
    line("user", uuid, parent, &json!({"role": "user", "content": format!("prompt {uuid}")}))
}

fn reply(uuid: &str, parent: &str, message: &str, calls: &[&str]) -> Value {
    let mut content = vec![json!({"type": "text", "text": format!("reply {uuid}")})];
    content.extend(calls.iter().map(|id| json!({"type": "tool_use", "id": id, "name": "Bash", "input": {}})));
    line("assistant", uuid, Some(parent), &json!({"id": message, "role": "assistant", "content": content}))
}

fn result(uuid: &str, parent: &str, call: &str, output: &str) -> Value {
    let content = json!([{"type": "tool_result", "tool_use_id": call, "content": output}]);
    line("user", uuid, Some(parent), &json!({"role": "user", "content": content}))
}

fn progress(uuid: &str, parent: &str) -> Value {
    json!({"type": "progress", "uuid": uuid, "parentUuid": parent, "data": {"type": "hook_progress"}})
}

fn boundary(uuid: &str) -> Value {
    json!({"type": "system", "subtype": "compact_boundary", "uuid": uuid, "parentUuid": null,
           "logicalParentUuid": "elsewhere", "content": "Conversation compacted"})
}

fn with(mut value: Value, extra: &Value) -> Value {
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    value
}

fn without_uuid(mut value: Value) -> Value {
    value.as_object_mut().unwrap().remove("uuid");
    value
}

fn write(dir: &Path, name: &str, lines: &[Value]) -> PathBuf {
    let path = dir.join(name);
    let text: String = lines.iter().map(|l| l.to_string() + "\n").collect();
    std::fs::write(&path, text).unwrap();
    path
}

fn open(paths: &[PathBuf]) -> (Transcript, u64) {
    let logs: Vec<Log> = paths.iter().map(|path| Log { path: path.clone(), end: None }).collect();
    let (transcript, token) = Transcript::open(&logs, TOKEN).unwrap();
    assert_eq!(token, Some(TOKEN));
    (transcript, TOKEN)
}

/// A page's lines by uuid (`?` for none), its seams and large rows.
fn items(page: &Page) -> Vec<String> {
    page.items
        .iter()
        .filter_map(|item| match item {
            Item::Line(line) => {
                let value: Value = serde_json::from_str(&line.text).unwrap();
                Some(value["uuid"].as_str().unwrap_or("?").to_owned())
            }
            Item::Seam(seam) if seam.kind == SeamKind::Earlier => Some(EARLIER.to_owned()),
            Item::Seam(_) => Some(SUMMARIZED.to_owned()),
            Item::Large(_) => Some(LARGE.to_owned()),
            Item::Hole(_) => None,
        })
        .collect()
}

fn uuids(page: &Page) -> Vec<String> {
    items(page).into_iter().filter(|item| !item.starts_with('<')).collect()
}

fn hole(page: &Page) -> Option<u64> {
    page.items.iter().find_map(|item| if let Item::Hole(t) = item { Some(*t) } else { None })
}

/// Fill the hole TOKEN names from DIRECTION by BUDGET, checking the page
/// reads something and never past the cap.
fn fill(transcript: &mut Transcript, token: u64, direction: Direction, budget: Budget) -> Page {
    let page = transcript.fill(token, direction, budget).unwrap();
    assert!(page.scanned > 0, "a page reads");
    assert!(page.scanned <= budget.cap(), "read {} past the cap {}", page.scanned, budget.cap());
    assert!(page.items.iter().filter(|item| !matches!(item, Item::Hole(_))).map(place).is_sorted(), "a page is in the file's order");
    page
}

/// Where the caller puts an item: at its line's place, a seam before its
/// line.
fn place(item: &Item) -> (usize, u64, bool) {
    match item {
        Item::Seam(seam) => (seam.segment, seam.offset, false),
        Item::Line(line) => (line.segment, line.offset, true),
        Item::Large(large) => (large.segment, large.offset, true),
        Item::Hole(_) => (usize::MAX, u64::MAX, true),
    }
}

/// Pages' items put in place, as the caller does: a seam a later fill
/// told may sit below rows an earlier page gave.
fn placed(mut items: Vec<Item>) -> Page {
    items.retain(|item| !matches!(item, Item::Hole(_)));
    items.sort_by_key(place);
    Page { items, ..Page::default() }
}

/// Every item, read from DIRECTION a page at a time; and the last page.
fn read_all(transcript: &mut Transcript, token: u64, direction: Direction, budget: Budget) -> (Vec<String>, Page) {
    let mut all = Vec::new();
    let mut next = Some(token);
    let mut last = Page::default();
    while let Some(token) = next {
        let page = fill(transcript, token, direction, budget);
        all.extend(page.items.iter().cloned());
        next = hole(&page);
        last = page;
    }
    (items(&placed(all)), last)
}

fn read_up(transcript: &mut Transcript, token: u64, budget: Budget) -> (Vec<String>, Page) {
    read_all(transcript, token, Direction::Up, budget)
}

/// Every item, read up in one page; and that page.
fn whole(paths: &[PathBuf]) -> (Vec<String>, Page) {
    let (mut transcript, token) = open(paths);
    read_up(&mut transcript, token, WIDE)
}

/// Every item, read down in one page.
fn forward(paths: &[PathBuf]) -> Vec<String> {
    let (mut transcript, token) = open(paths);
    items(&transcript.fill(token, Direction::Down, WIDE).unwrap())
}

/// Every item read from DIRECTION a page of BUDGET at a time.
fn paged(paths: &[PathBuf], direction: Direction, budget: Budget) -> Vec<String> {
    let (mut transcript, token) = open(paths);
    read_all(&mut transcript, token, direction, budget).0
}

/// N turns of a prompt, a reply with a call, and its result, their ids
/// led by PREFIX, the first prompt's parent PARENT: the lines and uuids.
fn turns(prefix: &str, n: usize, parent: Option<&str>) -> (Vec<Value>, Vec<String>) {
    let mut lines = Vec::new();
    let mut parent = parent.map(str::to_owned);
    for i in 0..n {
        let id = |kind: &str| format!("{prefix}{kind}{i}");
        lines.push(prompt(&id("p"), parent.as_deref()));
        lines.push(reply(&id("a"), &id("p"), &id("m"), &[&id("t")]));
        lines.push(result(&id("r"), &id("a"), &id("t"), &"output ".repeat(20)));
        parent = Some(id("r"));
    }
    let ids = lines.iter().map(|l| l["uuid"].as_str().unwrap().to_owned()).collect();
    (lines, ids)
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// Every way to read PATHS a row at a time from both ends, cut at each
/// place: K pages from one end, the rest from the other.  Each gives
/// EXPECTED, by `render`, its items put in place.
fn every_cut(paths: &[PathBuf], budget: Budget, expected: &[String], render: fn(&Page) -> Vec<String>) {
    for first in [Direction::Up, Direction::Down] {
        let other = if first == Direction::Up { Direction::Down } else { Direction::Up };
        for cut in 0.. {
            let (mut transcript, token) = open(paths);
            let (mut all, mut next, mut pages) = (Vec::new(), Some(token), 0);
            while let Some(token) = next {
                let direction = if pages < cut { first } else { other };
                let page = fill(&mut transcript, token, direction, budget);
                next = hole(&page);
                all.extend(page.items);
                pages += 1;
            }
            assert_eq!(render(&placed(all)), expected, "{first:?} {cut} pages, then {other:?}");
            if pages <= cut {
                break;
            }
        }
    }
}

#[test]
fn the_end_comes_first_from_a_turn_start() {
    let dir = tempfile::tempdir().unwrap();
    let (lines, ids) = turns("", 30, None);
    let path = write(dir.path(), "s.jsonl", &lines);
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let page = fill(&mut transcript, token, Direction::Up, Budget { lines: 5, bytes: 1 << 20, scan: 1 << 20 });
    assert!(matches!(page.items[0], Item::Hole(_)));
    assert_eq!(uuids(&page), ["p28", "a28", "r28", "p29", "a29", "r29"]);
    assert_eq!((transcript.hole(), hole(&page)), (Some(token), Some(token)));
    let (rest, last) = read_up(&mut transcript, hole(&page).unwrap(), Budget { lines: 4, bytes: 600, scan: 600 });
    assert_eq!([rest, uuids(&page)].concat(), ids);
    assert_eq!((last.unpaired, last.torn, last.writing), (0, 0, false));
    assert_eq!(transcript.hole(), None);
}

#[test]
fn a_line_not_going_on_from_the_one_before_gets_a_seam() {
    let dir = tempfile::tempdir().unwrap();
    let lines = [
        prompt("p", None),
        reply("a", "p", "m", &[]),
        prompt("old", Some("a")),
        reply("old-a", "old", "old-m", &[]),
        prompt("new", Some("a")),
        reply("new-a", "new", "new-m", &[]),
    ];
    let path = write(dir.path(), "seam.jsonl", &lines);
    let expected = strings(&["p", "a", "old", "old-a", EARLIER, "new", "new-a"]);
    assert_eq!(whole(std::slice::from_ref(&path)).0, expected);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    // Each turn on a page of its own, down (Sol's LOG-02) and up.
    let budget = Budget { lines: 1, bytes: 1 << 20, scan: 1 << 20 };
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let head = fill(&mut transcript, token, Direction::Down, budget);
    let old = fill(&mut transcript, hole(&head).unwrap(), Direction::Down, budget);
    let new = fill(&mut transcript, hole(&old).unwrap(), Direction::Down, budget);
    assert_eq!((items(&old), items(&new)), (strings(&["old", "old-a"]), strings(&[EARLIER, "new", "new-a"])));
    assert_eq!(paged(std::slice::from_ref(&path), Direction::Up, budget), expected);
    every_cut(&[path], ROW, &expected, items);
}

#[test]
fn a_compaction_is_one_summarized_seam_and_meta_system_progress_none() {
    let dir = tempfile::tempdir().unwrap();
    let summary = with(line("user", "sum", Some("b"), &json!({"role": "user", "content": "Summary of before"})),
                       &json!({"isCompactSummary": true}));
    let meta = with(line("user", "meta", Some("p2"), &json!({"role": "user", "content": "<system-reminder>x"})),
                    &json!({"isMeta": true}));
    let system = json!({"type": "system", "subtype": "local_command", "uuid": "sys", "parentUuid": "meta"});
    // Progress is never a link: the next prompt names the reply before it.
    let lines = [prompt("p1", None), reply("a1", "p1", "m1", &[]), boundary("b"), summary, prompt("p2", Some("sum")),
                 meta, system, reply("a2", "sys", "m2", &[]), progress("g", "a2"), prompt("p3", Some("a2"))];
    let path = write(dir.path(), "s.jsonl", &lines);
    let expected = strings(&["p1", "a1", SUMMARIZED, "sum", "p2", "a2", "p3"]);
    assert_eq!(whole(std::slice::from_ref(&path)).0, expected);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

#[test]
fn sidechains_are_not_shown_nor_links() {
    let dir = tempfile::tempdir().unwrap();
    let side = |uuid: &str, parent: Option<&str>| with(prompt(uuid, parent), &json!({"isSidechain": true}));
    let lines = [prompt("p1", None), side("s1", None), reply("a1", "p1", "m1", &[]), side("s2", Some("s1")),
                 prompt("p2", Some("a1"))];
    let path = write(dir.path(), "s.jsonl", &lines);
    assert_eq!(whole(std::slice::from_ref(&path)).0, ["p1", "a1", "p2"]);
    assert_eq!(forward(&[path]), ["p1", "a1", "p2"]);
}

/// Sol's LOG-01: B's result before A's, the next reply naming B's.
fn parallel_b_before_a(output_a: &str) -> [Value; 6] {
    [
        prompt("p", None),
        reply("c1", "p", "m", &["A"]),
        reply("c2", "c1", "m", &["B"]),
        result("rB", "c2", "B", "b"),
        result("rA", "c1", "A", output_a),
        reply("tail", "rB", "n", &[]),
    ]
}

/// A line may name any tool's result written since the last link that is
/// no result: parallel results come in any order.
#[test]
fn parallel_results_stay_where_they_were_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "p.jsonl", &parallel_b_before_a("a"));
    let expected = strings(&["p", "c1", "c2", "rB", "rA", "tail"]);
    assert_eq!(whole(std::slice::from_ref(&path)).0, expected);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    for last in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        let tail = fill(&mut transcript, token, Direction::Up, ROW);
        assert_eq!(uuids(&tail), ["tail"]);
        let middle = fill(&mut transcript, hole(&tail).unwrap(), Direction::Up, ROW);
        assert_eq!(middle.unpaired, 0, "the results' calls come with them");
        let head = match hole(&middle) {
            Some(token) => fill(&mut transcript, token, last, WIDE),
            None => Page::default(),
        };
        assert_eq!([items(&head), items(&middle), items(&tail)].concat(), expected);
    }
    every_cut(&[path], ROW, &expected, items);
}

#[test]
fn a_cut_keeps_a_result_with_its_call() {
    let dir = tempfile::tempdir().unwrap();
    let lines = [prompt("p1", None), reply("a1", "p1", "m1", &["A"]), result("r1", "a1", "A", &"x".repeat(1500))];
    let path = write(dir.path(), "s.jsonl", &lines);
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let page = fill(&mut transcript, token, Direction::Up, Budget { lines: 1, bytes: 100, scan: 8192 });
    assert_eq!((uuids(&page), page.unpaired), (strings(&["a1", "r1"]), 0));
    // A line past what a page may read ends it anyway, and it says what it cut.
    let long = line("assistant", "big", Some("a1"), &json!({"id": "m2", "content": [{"type": "text", "text": "z".repeat(OVER)}]}));
    let lines = [prompt("p1", None), reply("a1", "p1", "m1", &["A"]), long, result("r1", "big", "A", "x")];
    let (mut transcript, token) = open(&[write(dir.path(), "far.jsonl", &lines)]);
    let budget = Budget { lines: 1, bytes: 10, scan: 4096 };
    let cut = fill(&mut transcript, token, Direction::Up, budget);
    assert_eq!((uuids(&cut), cut.unpaired), (strings(&["r1"]), 1));
    let (rest, _) = read_up(&mut transcript, hole(&cut).unwrap(), budget);
    assert_eq!(rest, ["p1", "a1", LARGE]);
}

#[test]
fn a_line_being_written_is_passed_over_and_said() {
    let dir = tempfile::tempdir().unwrap();
    let (lines, ids) = turns("", 2, None);
    let path = write(dir.path(), "s.jsonl", &lines);
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut file, br#"{"type":"user","uuid":"torn","parentUuid":"r1","mess"#).unwrap();
    let (shown, last) = whole(std::slice::from_ref(&path));
    assert_eq!((shown, last.writing), (ids.clone(), true));
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let page = transcript.fill(token, Direction::Down, WIDE).unwrap();
    assert_eq!((uuids(&page), page.writing), (ids.clone(), true));
    // An end given inside a line: the line is not the snapshot's.
    let first = std::fs::read_to_string(&path).unwrap().lines().take(3).map(|l| l.len() as u64 + 1).sum::<u64>();
    let (mut transcript, token) = Transcript::open(&[Log { path: path.clone(), end: Some(first + 5) }], TOKEN).unwrap();
    assert_eq!(read_up(&mut transcript, token.unwrap(), WIDE).0, ids[..3]);
    let (_, none) = Transcript::open(&[Log { path, end: Some(0) }], TOKEN).unwrap();
    assert!(none.is_none());
}

/// Sol's freeze check: a hole reads the snapshot it was opened on.
#[test]
fn an_open_hole_completes_the_original_snapshot_after_an_append() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "live.jsonl", &[prompt("p", None), reply("a", "p", "m", &[])]);
    let line = prompt("live", Some("a")).to_string();
    let (first, rest) = line.as_bytes().split_at(10);
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(first).unwrap();
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let tail = fill(&mut transcript, token, Direction::Up, ROW);
    assert!(tail.writing);
    file.write_all(rest).unwrap();
    file.write_all(b"\n").unwrap();
    let head = transcript.fill(hole(&tail).unwrap(), Direction::Down, WIDE).unwrap();
    assert_eq!([uuids(&head), uuids(&tail)].concat(), ["p", "a"]);
    assert_eq!(whole(&[path]).0, ["p", "a", "live"]);
}

#[test]
fn reading_down_from_the_start_meets_reading_up() {
    let dir = tempfile::tempdir().unwrap();
    let (lines, ids) = turns("", 20, None);
    let path = write(dir.path(), "s.jsonl", &lines);
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let head = fill(&mut transcript, token, Direction::Down, Budget { lines: 5, bytes: 1 << 20, scan: 1 << 20 });
    assert_eq!(uuids(&head), ["p0", "a0", "r0", "p1", "a1", "r1"]);
    assert!(matches!(head.items.last(), Some(Item::Hole(_))));
    let (rest, _) = read_up(&mut transcript, hole(&head).unwrap(), Budget { lines: 3, bytes: 500, scan: 500 });
    assert_eq!([uuids(&head), rest].concat(), ids);
}

#[test]
fn logs_follow_one_another_and_no_seam_is_told_across_them() {
    let dir = tempfile::tempdir().unwrap();
    let first = write(dir.path(), "1.jsonl", &[prompt("p1", None), reply("a1", "p1", "m1", &[])]);
    let empty = write(dir.path(), "2.jsonl", &[]);
    let root = write(dir.path(), "3.jsonl", &[prompt("p2", None), reply("a2", "p2", "m2", &[])]);
    let other = write(dir.path(), "4.jsonl", &[prompt("p2", Some("elsewhere")), reply("a2", "p2", "m2", &[])]);
    for last in [root, other] {
        let paths = [first.clone(), empty.clone(), last];
        assert_eq!(whole(&paths).0, ["p1", "a1", "p2", "a2"]);
        assert_eq!(forward(&paths), ["p1", "a1", "p2", "a2"]);
        every_cut(&paths, ROW, &strings(&["p1", "a1", "p2", "a2"]), items);
    }
}

#[test]
fn a_parent_no_line_before_has_gets_a_seam_either_way() {
    let dir = tempfile::tempdir().unwrap();
    // Sol's LOG-06: a line with no uuid, the next prompt naming one; then
    // a prompt naming itself.
    let lines = [prompt("p1", None), reply("a1", "p1", "m1", &[]), without_uuid(reply("gone", "a1", "broken", &[])),
                 prompt("p2", Some("gone")), reply("a2", "p2", "m2", &[]), prompt("p3", Some("p3"))];
    let path = write(dir.path(), "broken.jsonl", &lines);
    let expected = strings(&["p1", "a1", "?", EARLIER, "p2", "a2", EARLIER, "p3"]);
    assert_eq!(whole(std::slice::from_ref(&path)).0, expected);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let budget = Budget { lines: 2, bytes: 1 << 20, scan: 1 << 20 };
    let head = fill(&mut transcript, token, Direction::Down, budget);
    assert_eq!(items(&head), ["p1", "a1", "?"]);
    let (rest, _) = read_up(&mut transcript, hole(&head).unwrap(), budget);
    assert_eq!([items(&head), rest].concat(), expected);
    every_cut(&[path], ROW, &expected, items);
}

#[test]
fn lines_end_a_page_with_no_turn_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut lines = vec![prompt("p", None)];
    let mut parent = "p".to_owned();
    for i in 0..30 {
        lines.push(reply(&format!("a{i}"), &parent, &format!("m{i}"), &[]));
        parent = format!("a{i}");
    }
    let (mut transcript, token) = open(&[write(dir.path(), "s.jsonl", &lines)]);
    let page = fill(&mut transcript, token, Direction::Up, Budget { lines: 4, bytes: 1 << 20, scan: 1 << 20 });
    assert_eq!(uuids(&page), ["a22", "a23", "a24", "a25", "a26", "a27", "a28", "a29"]);
    let page = fill(&mut transcript, hole(&page).unwrap(), Direction::Up, Budget { lines: 100, bytes: 300, scan: 1 << 20 });
    assert_eq!(uuids(&page).len(), 2, "shown bytes end it");
}

/// Sol's LOG-03, under file order: a hidden row between two blocks of one
/// message is never shown, and the blocks may fall on two pages (each is
/// drawn as its own line).
#[test]
fn hidden_rows_inside_a_message_are_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let side = with(prompt("side", None), &json!({"isSidechain": true}));
    let lines = [prompt("p", None), reply("a1", "p", "same", &[]), side, reply("a2", "a1", "same", &[])];
    let path = write(dir.path(), "blocks.jsonl", &lines);
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let (shown, _) = read_up(&mut transcript, token, Budget { lines: 50, bytes: 1 << 20, scan: 1 });
    assert_eq!(shown, ["p", "a1", "a2"]);
}

/// The store's `replace(token, page)`: a page names its own hole's token
/// for what it left, and nothing else; once all is read, no hole has it.
#[test]
fn a_hole_keeps_its_token_until_all_of_it_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut transcript, token) = open(&[write(dir.path(), "s.jsonl", &turns("", 3, None).0)]);
    assert_eq!(transcript.fill(77, Direction::Down, WIDE).unwrap_err(), Error::NoHole(77));
    let page = fill(&mut transcript, token, Direction::Up, ROW);
    assert_eq!(hole(&page), Some(token));
    let page = transcript.fill(token, Direction::Down, WIDE).unwrap();
    assert_eq!((hole(&page), transcript.hole()), (None, None));
    assert_eq!(transcript.fill(token, Direction::Up, WIDE).unwrap_err(), Error::NoHole(token));
}

// Sol's re-check of aae6a8cb5 and 31716e033, under the ruling of 12-03:
// every fill bounded, seams that stay on their line and claim nothing.

/// Sol's `gap_across_up_pages_moves_the_marker`: a shown line with no
/// uuid between a line and the seam the next one needs.
#[test]
fn a_seam_stays_on_its_line_across_every_cut() {
    let dir = tempfile::tempdir().unwrap();
    let lines = [prompt("base", None), reply("tip", "base", "m", &[]),
                 without_uuid(reply("legacy", "tip", "m2", &[])), prompt("edit", Some("base"))];
    let path = write(dir.path(), "gap.jsonl", &lines);
    let expected = strings(&["base", "tip", "?", EARLIER, "edit"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(std::slice::from_ref(&path), ROW, &expected, items);
    // A prompt with a parent and no uuid of its own: the same rule both ways.
    let lines = [prompt("base", None), reply("tip", "base", "m", &[]), without_uuid(prompt("noid", Some("base"))),
                 reply("r", "tip", "m2", &[])];
    let path = write(dir.path(), "noid.jsonl", &lines);
    let expected = strings(&["base", "tip", EARLIER, "?", "r"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `oversized_unfinished_tail_is_direction_dependent`: 50 MiB being
/// written after a prompt is framed a capped fill at a time either way.
#[test]
fn an_unfinished_record_past_the_cap_is_framed_a_fill_at_a_time() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "tail.jsonl", &[prompt("base", None)]);
    let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    log.write_all(br#"{"type":"assistant","message":{"content":""#).unwrap();
    log.write_all(&vec![b'x'; 50 * MIB]).unwrap();
    let small = Budget { lines: 10, bytes: 32 << 10, scan: 128 << 10 };
    for direction in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        let first = fill(&mut transcript, token, direction, small);
        if direction == Direction::Up {
            assert_eq!(first.scanned, small.cap());
        }
        let (rest, _) = read_all(&mut transcript, hole(&first).unwrap(), direction, small);
        let all = if direction == Direction::Up { [rest, items(&first)].concat() } else { [items(&first), rest].concat() };
        assert_eq!(all, ["base"], "{direction:?}");
    }
}

/// Sol's `first_record_prefetch_counts_but_exceeds_the_cap`: what a fill
/// reads ahead is held to the cap, and records past it are large rows.
#[test]
fn reading_ahead_stays_within_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let text = "x".repeat(9000);
    let records: Vec<_> = (0..100).map(|i| prompt(&format!("p{i}"), None)).map(|p| with(p, &json!({"message": {"content": text}}))).collect();
    let path = write(dir.path(), "prefetch.jsonl", &records);
    let budget = Budget { lines: 1, bytes: 1, scan: 16 << 10 };
    for direction in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        let page = fill(&mut transcript, token, direction, budget);
        assert_eq!(uuids(&page).len(), 1);
    }
    // Read whole at the tightest budget: no record under the threshold is large.
    let path = write(dir.path(), "five.jsonl", &records[..5]);
    let tight = Budget { lines: 1, bytes: 1, scan: 1000 };
    for direction in [Direction::Up, Direction::Down] {
        assert_eq!(paged(std::slice::from_ref(&path), direction, tight), ["p0", "p1", "p2", "p3", "p4"]);
    }
}

/// Sol's `a_complete_50_mib_line_is_admitted_by_the_first_line_exception`:
/// there is no such exception; the record is one large row.
#[test]
fn a_complete_record_past_the_cap_is_one_large_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "big.jsonl", &[reply("big", "base", "m", &[]).pipe(|mut big| {
        big["message"]["content"] = json!("x".repeat(50 * MIB));
        big
    })]);
    let size = std::fs::metadata(&path).unwrap().len();
    let small = Budget { lines: 10, bytes: 32 << 10, scan: 128 << 10 };
    for direction in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        let mut next = Some(token);
        let mut rows = Vec::new();
        while let Some(token) = next {
            let page = fill(&mut transcript, token, direction, small);
            rows.extend(page.items.iter().filter_map(|item| if let Item::Large(large) = item { Some(large.clone()) } else { None }));
            next = hole(&page);
        }
        assert_eq!(rows.len(), 1, "{direction:?}");
        assert_eq!((rows[0].segment, rows[0].offset, rows[0].len), (0, 0, size - 1));
    }
}

/// A hidden kind past the cap is dropped, and what follows it gets no seam
/// (its link is not known).
#[test]
fn a_hidden_record_past_the_cap_is_dropped_silently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hidden.jsonl");
    let attachment = format!(r#"{{"parentUuid":"a","isSidechain":false,"attachment":{{"type":"file","content":"{}"}},"type":"attachment","uuid":"att"}}"#, "y".repeat(OVER));
    let text = format!("{}\n{}\n{attachment}\n{}\n", prompt("p", None), reply("a", "p", "m", &[]), prompt("q", Some("nowhere")));
    std::fs::write(&path, text).unwrap();
    let budget = Budget { lines: 1, bytes: 1, scan: 8192 };
    for direction in [Direction::Up, Direction::Down] {
        assert_eq!(paged(std::slice::from_ref(&path), direction, budget), ["p", "a", "q"]);
    }
}

/// Sol's `short_tail_io_is_independent_of_large_prefix`.
#[test]
fn a_short_tail_reads_the_same_whatever_lies_before_it() {
    use std::io::{Seek, SeekFrom, Write};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("381m-sparse.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    file.seek(SeekFrom::Start(381 * MIB as u64 - MIB as u64)).unwrap();
    writeln!(file).unwrap();
    for i in 0..1150 {
        writeln!(file, "{}", with(prompt(&format!("p{i}"), None), &json!({"message": {"content": "x".repeat(900)}}))).unwrap();
    }
    let (mut transcript, token) = open(&[path]);
    let page = fill(&mut transcript, token, Direction::Up, Budget { lines: 10, bytes: 32 << 10, scan: 1 << 20 });
    assert_eq!(page.scanned, 256 << 10);
    assert_eq!(uuids(&page).len(), 10);
}

/// Sol's `summarize_to_checkpoint_drops_the_rewind_marker`: the boundary is
/// its own seam row, whatever its logical parent.
#[test]
fn summarizing_to_a_checkpoint_shows_its_seam() {
    let dir = tempfile::tempdir().unwrap();
    let summary = with(prompt("summary", Some("b")), &json!({"isCompactSummary": true}));
    let path = write(dir.path(), "checkpoint.jsonl", &[
        prompt("p1", None), reply("checkpoint", "p1", "m1", &[]), prompt("p2", Some("checkpoint")),
        reply("abandoned", "p2", "m2", &[]), with(boundary("b"), &json!({"logicalParentUuid": "checkpoint"})),
        summary, prompt("continue", Some("summary")),
    ]);
    let expected = strings(&["p1", "checkpoint", "p2", "abandoned", SUMMARIZED, "summary", "continue"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `plain_resume_with_phantom_parent_reports_a_rewind`: a seam, which
/// claims no rewind.
#[test]
fn a_resume_naming_a_parent_never_written_gets_a_seam() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "resume.jsonl", &[prompt("p1", None), reply("a1", "p1", "m", &[]), prompt("resume", Some("phantom"))]);
    let expected = strings(&["p1", "a1", EARLIER, "resume"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `down_lookahead_completes_only_within_the_allowance_after_a_record`.
#[test]
fn reading_down_ahead_stops_at_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let big = with(prompt("big", Some("base")), &json!({"message": {"content": "x".repeat(OVER + MIB)}}));
    let path = write(dir.path(), "ahead.jsonl", &[prompt("base", None), big]);
    let budget = Budget { lines: 1, bytes: 64 << 10, scan: 512 << 10 };
    let (mut transcript, token) = open(&[path]);
    let page = fill(&mut transcript, token, Direction::Down, budget);
    assert_eq!(page.scanned, budget.cap());
    assert_eq!(uuids(&page), ["base"]);
    assert!(hole(&page).is_some());
}

/// Sol's `a_summary_seed_and_cross_file_parent_make_no_mark`: a log that
/// begins at a boundary shows its seam, and nothing above it is named.
#[test]
fn a_log_beginning_at_a_boundary_shows_its_seam_only() {
    let dir = tempfile::tempdir().unwrap();
    let summary = with(prompt("summary", Some("b")), &json!({"isCompactSummary": true}));
    let path = write(dir.path(), "fork.jsonl", &[boundary("b"), summary, prompt("continue", Some("summary"))]);
    let expected = strings(&[SUMMARIZED, "summary", "continue"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `xml_prompt_after_a_restore_is_not_recognized_as_a_turn`: a seam
/// needs no turn's start.
#[test]
fn a_prompt_of_any_shape_gets_its_seam() {
    let dir = tempfile::tempdir().unwrap();
    let edit = line("user", "edit", Some("kept"), &json!({"role": "user", "content": "<task>Use the second approach</task>"}));
    let path = write(dir.path(), "restore.jsonl", &[prompt("base", None), reply("kept", "base", "m1", &[]),
        prompt("old", Some("kept")), reply("old-reply", "old", "m2", &[]), edit]);
    let expected = strings(&["base", "kept", "old", "old-reply", EARLIER, "edit"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `legacy_progress_parent_reports_a_rewind`: an older log's line
/// naming a progress line in its window goes on; one naming progress of
/// a window before gets a seam.
#[test]
fn a_line_naming_a_progress_line_in_its_window_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "legacy.jsonl", &[prompt("base", None), reply("tip", "base", "m", &[]),
        progress("g", "tip"), progress("g2", "g"), prompt("next", Some("g2")), prompt("stray", Some("g"))]);
    let expected = strings(&["base", "tip", "next", EARLIER, "stray"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's token probe: the caller's token survives mixed fills, and a
/// foreign one is refused, leaving the hole as it was.
#[test]
fn the_token_survives_mixed_fills_and_refused_foreign_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let first = write(dir.path(), "1.jsonl", &[prompt("p1", None), reply("a1", "p1", "m", &[])]);
    let last = write(dir.path(), "2.jsonl", &[prompt("p2", None), reply("a2", "p2", "m", &[])]);
    let empty = write(dir.path(), "0.jsonl", &[]);
    let logs = [empty.clone(), first, empty.clone(), last, empty].map(|path| Log { path, end: None });
    for token in [0_u64, 77, TOKEN, u64::MAX] {
        let foreign = !token;
        let (mut transcript, initial) = Transcript::open(&logs, token).unwrap();
        assert_eq!(initial, Some(token));
        let steps = [(Direction::Up, "a2"), (Direction::Down, "p1"), (Direction::Up, "p2"), (Direction::Down, "a1")];
        for (index, (direction, id)) in steps.into_iter().enumerate() {
            assert_eq!(transcript.fill(foreign, direction, WIDE).unwrap_err(), Error::NoHole(foreign));
            assert_eq!(transcript.hole(), Some(token));
            let page = fill(&mut transcript, token, direction, ROW);
            let holes: Vec<_> = page.items.iter().filter_map(|item| if let Item::Hole(t) = item { Some(*t) } else { None }).collect();
            assert_eq!(holes, (index < 3).then_some(token).into_iter().collect::<Vec<_>>());
            if index < 3 {
                let edge = if direction == Direction::Up { page.items.first() } else { page.items.last() };
                assert_eq!(edge, Some(&Item::Hole(token)));
            }
            assert_eq!(uuids(&page), [id]);
            assert_eq!(transcript.hole(), (index < 3).then_some(token));
        }
        assert_eq!(transcript.fill(token, Direction::Up, WIDE).unwrap_err(), Error::NoHole(token));
    }
}

#[test]
fn an_empty_transcript_has_no_token() {
    let (mut transcript, initial) = Transcript::open(&[], 77).unwrap();
    assert_eq!((initial, transcript.hole()), (None, None));
    for direction in [Direction::Up, Direction::Down] {
        assert_eq!(transcript.fill(77, direction, WIDE).unwrap_err(), Error::NoHole(77));
    }
}

#[test]
fn a_log_cut_short_is_an_error_and_leaves_no_hole() {
    for direction in [Direction::Up, Direction::Down] {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "cut.jsonl", &[prompt("p", None)]);
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        std::fs::OpenOptions::new().write(true).open(path).unwrap().set_len(0).unwrap();
        assert!(matches!(transcript.fill(token, direction, WIDE), Err(Error::Io(std::io::ErrorKind::UnexpectedEof, _))));
        assert_eq!(transcript.hole(), None);
        assert_eq!(transcript.fill(token, direction, WIDE).unwrap_err(), Error::NoHole(token));
    }
}

/// A log the test writes a line at a time, and the rows a reader must give
/// for it, said by hand as each line is written: physical places and raw
/// text, not what any reader gave.
#[derive(Default)]
struct Script {
    logs: Vec<String>,
    rows: Vec<String>,
}

/// What a line written is to the chat.
#[derive(Clone, Copy)]
enum Row {
    Shown,
    Hidden,
    Large,
    Summarized,
}

impl Script {
    fn place(&self) -> String {
        format!("{}:{}", self.logs.len() - 1, self.logs.last().map_or(0, String::len))
    }

    /// Write TEXT as a line: SEAM, whether a seam comes before it; ROW,
    /// what it is.
    fn put(&mut self, text: &str, seam: bool, row: Row) {
        let place = self.place();
        if seam {
            self.rows.push(format!("{place} seam {EARLIER}"));
        }
        match row {
            Row::Shown => self.rows.push(format!("{place} line {text}")),
            Row::Large => self.rows.push(format!("{place} large {}", text.len())),
            Row::Summarized => self.rows.push(format!("{place} seam {SUMMARIZED}")),
            Row::Hidden => {}
        }
        let log = self.logs.last_mut().unwrap();
        log.push_str(text);
        log.push('\n');
    }

    fn shown(&mut self, value: &Value) {
        self.put(&value.to_string(), false, Row::Shown);
    }

    fn write(&self, dir: &Path) -> Vec<PathBuf> {
        self.logs.iter().enumerate().map(|(i, text)| {
            let path = dir.join(format!("{i}.jsonl"));
            std::fs::write(&path, text).unwrap();
            path
        }).collect()
    }
}

/// A page's rows by place and raw text.
fn rows(page: &Page) -> Vec<String> {
    page.items
        .iter()
        .filter_map(|item| match item {
            Item::Line(line) => Some(format!("{}:{} line {}", line.segment, line.offset, line.text)),
            Item::Seam(seam) => {
                let kind = if seam.kind == SeamKind::Earlier { EARLIER } else { SUMMARIZED };
                Some(format!("{}:{} seam {kind}", seam.segment, seam.offset))
            }
            Item::Large(large) => Some(format!("{}:{} large {}", large.segment, large.offset, large.len)),
            Item::Hole(_) => None,
        })
        .collect()
}

/// A record HUGE bytes long that the chat shows, `message` before `type`
/// as an assistant line has it.
fn huge_reply(uuid: &str, parent: &str, huge: usize) -> String {
    format!(r#"{{"parentUuid":"{parent}","isSidechain":false,"message":{{"role":"assistant","content":[{{"type":"text","text":"{}"}}]}},"type":"assistant","uuid":"{uuid}"}}"#, "z".repeat(huge))
}

/// Logs with each thing a page must keep in its place, and the rows for
/// them: seams of each cause and none where a line goes on, parallel
/// results out of order, progress, sidechain, meta and torn lines, a
/// compaction, records past any cap (one shown, one hidden), an empty log,
/// a torn end of a log and a line still being written.
fn mixed(huge: usize) -> Script {
    let mut s = Script::default();
    s.logs.push(String::new());
    s.shown(&prompt("xp0", None));
    s.put("not json", false, Row::Hidden);
    // After a torn line the link is not known: no seam.
    s.shown(&reply("xa0", "nowhere", "xm0", &["xt0"]));
    s.shown(&result("xr0", "xa0", "xt0", "out"));
    for line in turns("t", 4, Some("xr0")).0 {
        s.shown(&line);
    }
    s.shown(&prompt("q", Some("tr3")));
    for line in parallel_b_before_a("a").iter().skip(1) {
        let mut line = line.clone();
        if line["parentUuid"] == "p" {
            line["parentUuid"] = json!("q");
        }
        s.shown(&line);
    }
    s.shown(&prompt("old", Some("tail")));
    s.shown(&reply("old-a", "old", "mo", &[]));
    s.put(&progress("g1", "old-a").to_string(), false, Row::Hidden);
    s.put(&prompt("new", Some("tail")).to_string(), true, Row::Shown);
    s.shown(&reply("n1", "new", "mn", &[]));
    s.put(&with(prompt("side", None), &json!({"isSidechain": true})).to_string(), false, Row::Hidden);
    s.shown(&reply("n2", "n1", "mn", &[]));
    s.shown(&without_uuid(reply("legacy", "n2", "ml", &[])));
    s.put(&prompt("edit", Some("n1")).to_string(), true, Row::Shown);
    s.shown(&reply("e-a", "edit", "me", &[]));
    s.put(&progress("g2", "e-a").to_string(), false, Row::Hidden);
    s.shown(&prompt("pg", Some("g2")));
    s.shown(&reply("pg-a", "pg", "mp", &[]));
    s.put(&boundary("b").to_string(), false, Row::Summarized);
    s.shown(&with(line("user", "sum", Some("b"), &json!({"content": "Summary"})), &json!({"isCompactSummary": true})));
    s.put(&with(line("user", "meta", Some("sum"), &json!({"content": "<x>"})), &json!({"isMeta": true})).to_string(), false, Row::Hidden);
    s.put(&huge_reply("huge", "meta", huge), false, Row::Large);
    let attachment = format!(r#"{{"parentUuid":"huge","isSidechain":false,"attachment":{{"type":"file","content":"{}"}},"type":"attachment","uuid":"att"}}"#, "y".repeat(huge));
    s.put(&attachment, false, Row::Hidden);
    // After a record not read the link is not known: no seam.
    s.shown(&prompt("after", Some("unknown")));
    s.shown(&reply("after-a", "after", "ma", &[]));
    s.put(&prompt("resume", Some("phantom")).to_string(), true, Row::Shown);
    s.shown(&reply("ra", "resume", "mr", &[]));
    for line in turns("y", 2, Some("ra")).0 {
        s.shown(&line);
    }
    s.logs.last_mut().unwrap().push_str(r#"{"type":"user","uuid":"cut""#);
    s.logs.push(String::new());
    s.logs.push(String::new());
    // No seam across logs.
    s.shown(&prompt("zp0", Some("yr1-elsewhere")));
    s.shown(&reply("za0", "zp0", "mz", &[]));
    s.logs.last_mut().unwrap().push_str(r#"{"type":"user","uuid":"live","mess"#);
    s
}

/// Pages filled in any order, from either side, at budgets from one row to
/// half a megabyte, give the rows said by hand, each read within its cap,
/// every torn line counted once and the line being written said.
#[test]
fn any_order_of_fills_gives_the_rows_said_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let huge = OVER;
    let script = mixed(huge);
    let paths = script.write(dir.path());
    let expected = &script.rows;
    assert_eq!(expected.iter().filter(|row| row.ends_with(EARLIER)).count(), 3);
    let large = Budget { lines: 1000, bytes: 64 << 10, scan: 256 << 10 };
    assert!(large.cap() < huge as u64 && huge as u64 > Transcript::LARGE);
    for budget in [ROW, large] {
        for direction in [Direction::Up, Direction::Down] {
            let (mut transcript, token) = open(&paths);
            let mut all = Vec::new();
            let mut next = Some(token);
            while let Some(token) = next {
                let page = fill(&mut transcript, token, direction, budget);
                // The snapshot ends in the line being written: every fill says it.
                assert!(page.writing, "{direction:?} by {budget:?}");
                next = hole(&page);
                all.extend(page.items);
            }
            assert_eq!(&rows(&placed(all)), expected, "{direction:?} by {budget:?}");
        }
    }
    let mut seed: u64 = 7;
    for _ in 0..60 {
        let (mut transcript, token) = open(&paths);
        let mut pages: Vec<Item> = vec![Item::Hole(token)];
        let mut torn = 0;
        while let Some(i) = pages.iter().position(|item| matches!(item, Item::Hole(_))) {
            let Item::Hole(token) = pages[i] else { unreachable!() };
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let direction = if seed >> 63 == 0 { Direction::Up } else { Direction::Down };
            let budget = match (seed >> 40) % 4 {
                0 => ROW,
                1 => large,
                _ => Budget { lines: 1 + (seed >> 20) as usize % 6, bytes: 1 + (seed >> 8) % 3000, scan: 4096 + (seed >> 30) % 60_000 },
            };
            let page = fill(&mut transcript, token, direction, budget);
            assert!(page.items.iter().filter(|item| matches!(item, Item::Hole(_))).all(|item| *item == Item::Hole(TOKEN)));
            assert!(page.writing);
            torn += page.torn;
            pages.splice(i..=i, page.items);
        }
        assert_eq!(&rows(&placed(pages)), expected);
        assert_eq!(torn, 2);
    }
}

/// Every cut between two rows of the mixed logs, a row at a time from each
/// side.
#[test]
fn every_cut_of_the_mixed_logs_gives_the_rows_said_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let script = mixed(OVER);
    let paths = script.write(dir.path());
    let row = Budget { lines: 1, bytes: 1, scan: 2048 };
    assert!(row.cap() < OVER as u64);
    every_cut(&paths, row, &script.rows, rows);
}

// Sol's last check of 531756941: one threshold, `writing` on every fill,
// the window by membership, and a seam kept across a hard stop.

/// Sol's `the_cap_discards_a_real_seam_below_a_tool_result` (LOG-08): the
/// cap stops reading up below a call, its result already given, with the
/// seam of the prompt under it undecided.  A later fill tells it at its
/// line, below rows already given.
#[test]
fn a_seam_held_across_a_hard_stop_is_told_at_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let call = line("assistant", "call", Some("base"), &json!({"id": "m", "role": "assistant",
        "content": [{"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": "x".repeat(8192)}}]}));
    let lines = [prompt("base", None), call, result("result", "call", "t", &"x".repeat(4 * MIB - 512)),
                 prompt("edit", Some("base"))];
    assert!(lines.iter().all(|line| (line.to_string().len() as u64) < Transcript::LARGE));
    let path = write(dir.path(), "restore.jsonl", &lines);
    let expected = strings(&["base", "call", "result", EARLIER, "edit"]);
    let budget = Budget { lines: 50, bytes: 1024, scan: 4 * MIB as u64 };
    assert_eq!(budget.cap(), Transcript::LARGE + Transcript::HEAD);
    for direction in [Direction::Up, Direction::Down] {
        assert_eq!(paged(std::slice::from_ref(&path), direction, budget), expected, "{direction:?}");
    }
    // Read up, the seam comes on a page after the one with its line.
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let (mut next, mut pages) = (Some(token), Vec::new());
    while let Some(token) = next {
        let page = fill(&mut transcript, token, Direction::Up, budget);
        next = hole(&page);
        pages.push(items(&page));
    }
    let told = pages.iter().position(|page| page.contains(&EARLIER.to_owned())).unwrap();
    let edit = pages.iter().position(|page| page.contains(&"edit".to_owned())).unwrap();
    assert!(told > edit, "{pages:?}");
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `the_same_complete_record_is_large_only_at_the_tighter_budget`
/// (LOG-10): whether a record is a large row is its length's, never the
/// budget's.
#[test]
fn a_record_is_large_by_its_length_alone() {
    let dir = tempfile::tempdir().unwrap();
    let text = |len: usize| reply("reply", "base", "m", &[]).pipe(|mut reply| {
        reply["message"]["content"] = json!("x".repeat(len));
        reply
    });
    let small = write(dir.path(), "small.jsonl", &[text(8000)]);
    let over = write(dir.path(), "over.jsonl", &[text(usize::try_from(Transcript::LARGE).unwrap())]);
    for direction in [Direction::Up, Direction::Down] {
        for budget in [Budget { lines: 1, bytes: 1, scan: 4096 }, WIDE] {
            assert_eq!(paged(std::slice::from_ref(&small), direction, budget), ["reply"], "{direction:?} {budget:?}");
            assert_eq!(paged(std::slice::from_ref(&over), direction, budget), [LARGE], "{direction:?} {budget:?}");
        }
    }
}

/// Sol's `down_hides_writing_when_the_cap_stops_inside_the_partial_tail`
/// (LOG-12) and `writing_follows_the_open_snapshot_even_after_reading_past_the_tail`:
/// every fill of a snapshot that ends in the line being written says so,
/// whichever way it reads and wherever it stops, past the line too.
#[test]
fn every_fill_of_a_snapshot_ending_in_a_line_being_written_says_so() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "partial.jsonl", &[prompt("base", None)]);
    let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    log.write_all(br#"{"type":"assistant","message":{"content":""#).unwrap();
    log.write_all(&vec![b'x'; OVER * 2]).unwrap();
    let budget = Budget { lines: 1, bytes: 1, scan: 512 };
    let (mut transcript, token) = open(std::slice::from_ref(&path));
    let first = fill(&mut transcript, token, Direction::Down, budget);
    assert_eq!((uuids(&first), first.writing), (strings(&["base"]), true));
    let mut next = hole(&first);
    let mut framing = 0;
    while let Some(token) = next {
        let page = fill(&mut transcript, token, Direction::Down, budget);
        assert!(page.writing && uuids(&page).is_empty());
        framing += usize::from(hole(&page).is_some());
        next = hole(&page);
    }
    assert!(framing > 0, "a fill stopped inside the line");
    let (mut transcript, token) = open(&[path]);
    let mut next = Some(token);
    let mut said = Vec::new();
    while let Some(token) = next {
        let page = fill(&mut transcript, token, Direction::Up, budget);
        said.push((uuids(&page), page.writing));
        next = hole(&page);
    }
    // Each fill framing the line says it, and the fill after, reading what
    // lies before the line.
    let (last, framing) = said.split_last().unwrap();
    assert_eq!(last, &(strings(&["base"]), true), "{said:?}");
    assert!(framing.len() > 1 && framing.iter().all(|(shown, writing)| shown.is_empty() && *writing), "{said:?}");
    // Once one fill passed the line, a fill from either side still says it;
    // a snapshot ending with its newline never does.
    let short = write(dir.path(), "short.jsonl", &[prompt("p1", None), prompt("p2", Some("p1"))]);
    let whole_lines = std::fs::read(&short).unwrap();
    let mut log = std::fs::OpenOptions::new().append(true).open(&short).unwrap();
    log.write_all(br#"{"type":"assistant","message":{"content":""#).unwrap();
    let tight = Budget { lines: 1, bytes: 0, scan: 1 };
    for direction in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&short));
        let first = fill(&mut transcript, token, Direction::Up, tight);
        assert!(first.writing && uuids(&first).is_empty());
        let second = fill(&mut transcript, hole(&first).unwrap(), direction, tight);
        assert!(second.writing, "{direction:?}");
    }
    let done = dir.path().join("done.jsonl");
    std::fs::write(&done, whole_lines).unwrap();
    for direction in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&done));
        let mut next = Some(token);
        while let Some(token) = next {
            let page = fill(&mut transcript, token, direction, tight);
            assert!(!page.writing, "{direction:?}");
            next = hole(&page);
        }
    }
}

/// Sol's `exactly_at_the_threshold_is_whole_in_both_directions_and_budgets`:
/// a record of `Transcript::LARGE` bytes or fewer is a line, one byte more
/// a large row of its exact length, whichever way and budget.
#[test]
fn a_record_of_the_threshold_is_whole_and_one_byte_more_large() {
    let dir = tempfile::tempdir().unwrap();
    let threshold = usize::try_from(Transcript::LARGE).unwrap();
    let wrapper = reply("a", "base", "m", &[]).pipe(|mut reply| {
        reply["message"]["content"] = json!("");
        reply
    });
    let overhead = wrapper.to_string().len();
    for size in [threshold - 1, threshold, threshold + 1] {
        let mut record = wrapper.clone();
        record["message"]["content"] = json!("x".repeat(size - overhead));
        assert_eq!(record.to_string().len(), size);
        let path = write(dir.path(), "edge.jsonl", &[record]);
        for direction in [Direction::Up, Direction::Down] {
            for budget in [Budget { lines: 1, bytes: 0, scan: 1 }, WIDE] {
                let (mut transcript, token) = open(std::slice::from_ref(&path));
                let (mut next, mut all) = (Some(token), Vec::new());
                while let Some(token) = next {
                    let page = fill(&mut transcript, token, direction, budget);
                    next = hole(&page);
                    all.extend(page.items.into_iter().filter(|item| !matches!(item, Item::Hole(_))));
                }
                match all.as_slice() {
                    [Item::Line(line)] => {
                        assert!(size <= threshold, "{size} {direction:?} {budget:?}");
                        assert_eq!((line.segment, line.offset, line.text.len()), (0, 0, size));
                    }
                    [Item::Large(large)] => {
                        assert!(size > threshold, "{size} {direction:?} {budget:?}");
                        assert_eq!((large.segment, large.offset, large.len), (0, 0, size as u64));
                    }
                    other => panic!("{size} {direction:?} {budget:?}: {other:?}"),
                }
            }
        }
    }
}

/// Sol's `late_emission_retains_the_exact_target_offset`: the seam a later
/// fill tells, up or down, carries its line's exact offset.
#[test]
fn a_late_seam_carries_its_lines_exact_offset() {
    let dir = tempfile::tempdir().unwrap();
    let call = line("assistant", "call", Some("base"), &json!({"id": "m", "role": "assistant",
        "content": [{"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": "x".repeat(8192)}}]}));
    let lines = [prompt("base", None), call, result("result", "call", "t", &"x".repeat(4 * MIB - 512)),
                 prompt("edit", Some("base"))];
    let edit = lines[..3].iter().map(|line| line.to_string().len() as u64 + 1).sum::<u64>();
    let path = write(dir.path(), "late.jsonl", &lines);
    let budget = Budget { lines: 50, bytes: 1024, scan: 4 * MIB as u64 };
    for then in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        let first = fill(&mut transcript, token, Direction::Up, budget);
        assert!(first.items.iter().any(|item| matches!(item, Item::Line(line) if line.offset == edit)));
        assert!(!first.items.iter().any(|item| matches!(item, Item::Seam(_))));
        let (mut next, mut seams) = (hole(&first), Vec::new());
        while let Some(token) = next {
            let page = fill(&mut transcript, token, then, budget);
            next = hole(&page);
            seams.extend(page.items.iter().filter_map(|item| match item {
                Item::Seam(seam) => Some((seam.segment, seam.offset, seam.kind)),
                _ => None,
            }));
        }
        assert_eq!(seams, [(0, edit, SeamKind::Earlier)], "{then:?}");
    }
}

/// Sol's `late_progress_from_an_earlier_parallel_call_is_in_the_same_window`
/// (LOG-11): progress written after the last link is in its window,
/// whatever line it hangs from.
#[test]
fn late_progress_of_an_earlier_call_is_in_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let call = |uuid: &str, parent: &str| line("assistant", uuid, Some(parent), &json!({"id": "same", "role": "assistant",
        "content": [{"type": "tool_use", "id": uuid, "name": "Bash", "input": {}}]}));
    let path = write(dir.path(), "late.jsonl", &[prompt("p", None), call("call-a", "p"), call("call-b", "call-a"),
        progress("g", "call-a"), prompt("next", Some("g"))]);
    let expected = strings(&["p", "call-a", "call-b", "next"]);
    assert_eq!(forward(std::slice::from_ref(&path)), expected);
    assert_eq!(whole(std::slice::from_ref(&path)).0, expected);
    every_cut(&[path], ROW, &expected, items);
}

/// Sol's `late_type_uses_attachment_and_preserves_the_unknown`: a large
/// record's head cut inside `attachment` hides it; inside `message` or an
/// unfamiliar key, it is a large row.
#[test]
fn a_large_records_kind_is_told_by_its_head() {
    use std::fmt::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("head.jsonl");
    let mut text = String::new();
    for key in ["attachment", "message", "unfamiliar"] {
        let kind = if key == "attachment" { "attachment" } else { "assistant" };
        writeln!(text, r#"{{"{key}":{{"content":"{}"}},"type":"{kind}"}}"#, "x".repeat(OVER)).unwrap();
    }
    std::fs::write(&path, text).unwrap();
    let budget = Budget { lines: 5, bytes: 1, scan: 4096 };
    for direction in [Direction::Up, Direction::Down] {
        let (mut transcript, token) = open(std::slice::from_ref(&path));
        let (mut next, mut rows) = (Some(token), Vec::new());
        while let Some(token) = next {
            let page = fill(&mut transcript, token, direction, budget);
            next = hole(&page);
            rows.extend(page.items.into_iter().filter(|item| !matches!(item, Item::Hole(_))));
        }
        let offsets: Vec<_> = rows.iter().map(|item| if let Item::Large(large) = item { large.offset } else { panic!("{item:?}") }).collect();
        assert_eq!(offsets.len(), 2, "{direction:?}");
        assert!(!offsets.contains(&0), "{direction:?}");
    }
}

/// Sol's `summarized_seam_survives_without_attributing_a_rewind`: a
/// compaction is one summarized seam and no other.
#[test]
fn a_compaction_claims_no_earlier_point() {
    let dir = tempfile::tempdir().unwrap();
    let summary = with(prompt("summary", Some("b")), &json!({"isCompactSummary": true}));
    let path = write(dir.path(), "sum.jsonl", &[prompt("p", None),
        with(boundary("b"), &json!({"logicalParentUuid": "old"})), summary]);
    for direction in [Direction::Up, Direction::Down] {
        assert_eq!(paged(std::slice::from_ref(&path), direction, WIDE), ["p", SUMMARIZED, "summary"], "{direction:?}");
    }
}

/// `.pipe` for building a value in place.
trait Pipe: Sized {
    fn pipe(self, f: impl FnOnce(Self) -> Self) -> Self {
        f(self)
    }
}

impl Pipe for Value {}

#[cfg(target_os = "linux")]
mod io_bounds {
    use super::*;

    /// What reading this thread's counters adds to them.
    const SLACK: u64 = 1024;

    /// Bytes this thread has read, buffered positional reads included.
    fn thread_rchar() -> u64 {
        std::fs::read_to_string("/proc/thread-self/io")
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("rchar: "))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// Sol's LOG-04, first: a long record being written is not scanned
    /// for its start, by opening or by the first page.
    #[test]
    fn opening_a_partial_tail_has_bounded_io() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "partial.jsonl", &[prompt("p", None)]);
        let mut log = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        log.write_all(br#"{"type":"user","uuid":"big","message":{"content":""#).unwrap();
        log.write_all(&vec![b'x'; 8 << 20]).unwrap();
        let before = thread_rchar();
        let (mut transcript, token) = Transcript::open(&[Log { path, end: None }], TOKEN).unwrap();
        assert!(thread_rchar() - before < 1 << 20);
        let before = thread_rchar();
        let budget = Budget { lines: 20, bytes: 64 << 10, scan: 256 << 10 };
        let page = transcript.fill(token.unwrap(), Direction::Up, budget).unwrap();
        let read = thread_rchar() - before;
        assert!(page.scanned <= read && read <= budget.cap() + SLACK, "read {read}, reported {}", page.scanned);
        assert!(uuids(&page).is_empty() && hole(&page).is_some() && page.writing);
    }

    /// Sol's LOG-04, second: a large record above a page's edge is not read.
    #[test]
    fn excluded_lookahead_has_bounded_io() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "whole.jsonl", &[
            prompt("p", None),
            reply("c", "p", "m", &["A"]),
            result("big", "c", "A", &"x".repeat(8 << 20)),
            reply("tail", "big", "n", &[]),
        ]);
        let (mut transcript, token) = open(&[path]);
        let before = thread_rchar();
        let page = transcript.fill(token, Direction::Up, ROW).unwrap();
        let actual = thread_rchar() - before;
        assert_eq!(uuids(&page), ["tail"]);
        assert!(page.scanned <= actual && actual <= ROW.cap() + SLACK, "read {actual}, reported {}", page.scanned);
    }

    /// Every fill of the mixed logs reads what it says, within its cap.
    #[test]
    fn every_fill_reads_what_it_says_within_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let paths = mixed(300_000).write(dir.path());
        for (direction, budget) in [(Direction::Up, ROW), (Direction::Down, ROW), (Direction::Up, Budget { lines: 7, bytes: 900, scan: 10_000 })] {
            let (mut transcript, token) = open(&paths);
            let mut next = Some(token);
            while let Some(token) = next {
                let before = thread_rchar();
                let page = transcript.fill(token, direction, budget).unwrap();
                let read = thread_rchar() - before;
                assert!(page.scanned <= read && read <= page.scanned + SLACK, "read {read}, reported {}", page.scanned);
                assert!(page.scanned <= budget.cap());
                next = hole(&page);
            }
        }
    }

    /// The first two pages read the same, and say so, whatever the log's size.
    #[test]
    fn the_first_pages_read_the_same_whatever_the_log_size() {
        let dir = tempfile::tempdir().unwrap();
        let budget = Budget { lines: 10, bytes: 32 << 10, scan: 4 << 20 };
        let mut reads = Vec::new();
        for megabytes in [1, 8, 32] {
            let filler = result("fill", "none", "none", &"f".repeat(4000));
            let mut lines: Vec<Value> = std::iter::repeat_n(filler, megabytes * 256).collect();
            lines.extend(turns("z", 40, None).0);
            let path = write(dir.path(), &format!("{megabytes}.jsonl"), &lines);
            let before = thread_rchar();
            let (mut transcript, token) = open(&[path]);
            let page = transcript.fill(token, Direction::Up, budget).unwrap();
            let next = transcript.fill(hole(&page).unwrap(), Direction::Up, budget).unwrap();
            reads.push((thread_rchar() - before, page.scanned, uuids(&page).len(), next.scanned));
        }
        assert!(reads.iter().all(|r| (r.1, r.2, r.3) == (reads[0].1, reads[0].2, reads[0].3)), "{reads:?}");
        assert!(reads.iter().all(|r| r.0 < 1 << 20), "{reads:?}");
    }
}

#[test]
fn codex_rollout_pages_turns_with_paired_tool_calls() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let body = concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t1\"}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"turn one\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ans one\"}]}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"u1\"}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"turn two\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call\",\"name\":\"Bash\",\"call_id\":\"k2\",\"input\":\"ls\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"custom_tool_call_output\",\"call_id\":\"k2\",\"output\":\"a\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ans two\"}]}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"u2\"}}\n",
    );
    std::fs::write(&path, body).unwrap();
    let (mut tx, tok) = Transcript::open_with(&[Log { path, end: None }], 1, romacs_vm::agent_log::Format::Codex).unwrap();
    let tok = tok.unwrap();
    let p1 = tx.fill(tok, Direction::Up, Budget { lines: 3, bytes: 1 << 20, scan: 1 << 20 }).unwrap();
    assert_eq!(p1.unpaired, 0);
    let p1_texts: Vec<&str> = p1.items.iter().filter_map(|i| match i { Item::Line(l) => Some(l.text.as_str()), _ => None }).collect();
    assert!(p1_texts.iter().any(|t| t.contains("turn two")));
    assert!(p1_texts.iter().any(|t| t.contains("k2")));
    assert!(!p1_texts.iter().any(|t| t.contains("turn one")));
    let p2 = tx.fill(tok, Direction::Up, Budget { lines: 10, bytes: 1 << 20, scan: 1 << 20 }).unwrap();
    assert!(tx.hole().is_none());
    let p2_texts: Vec<&str> = p2.items.iter().filter_map(|i| match i { Item::Line(l) => Some(l.text.as_str()), _ => None }).collect();
    assert!(p2_texts.iter().any(|t| t.contains("turn one")));
}

#[test]
fn journal_pages_tail_turns_with_streaming_deltas_and_rejects_directories() {
    let dir = tempfile::tempdir().unwrap();
    let subdir = dir.path().join("is-a-dir");
    std::fs::create_dir(&subdir).unwrap();
    assert!(Transcript::open_with(&[Log { path: subdir, end: None }], 1, romacs_vm::agent_log::Format::Journal).is_err());

    let path = dir.path().join("journal.jsonl");
    let mut body = String::from("{\"out\":{\"id\":\"session/new:1\",\"result\":{\"sessionId\":\"s1\"}},\"seq\":1,\"t\":1.0}\n");
    let mut seq = 1usize;
    for turn in 1..=6 {
        seq += 1;
        body.push_str(&format!(
            "{{\"in\":{{\"id\":\"session/prompt:{turn}\",\"method\":\"session/prompt\",\"params\":{{\"prompt\":[{{\"type\":\"text\",\"text\":\"p{turn}\"}}]}}}},\"seq\":{seq},\"t\":1.0}}\n"
        ));
        for d in 0..80 {
            seq += 1;
            body.push_str(&format!(
                "{{\"out\":{{\"method\":\"session/update\",\"params\":{{\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"r{turn}.{d} \"}}}}}}}},\"seq\":{seq},\"t\":1.0}}\n"
            ));
        }
        seq += 1;
        body.push_str(&format!(
            "{{\"out\":{{\"id\":\"session/prompt:{turn}\",\"result\":{{\"stopReason\":\"end_turn\"}}}},\"seq\":{seq},\"t\":1.0}}\n"
        ));
    }
    std::fs::write(&path, &body).unwrap();
    let (mut tx, tok) = Transcript::open_with(&[Log { path, end: None }], 1, romacs_vm::agent_log::Format::Journal).unwrap();
    let tok = tok.unwrap();
    let p1 = tx.fill(tok, Direction::Up, Budget { lines: 4, bytes: 512 << 10, scan: 4 << 20 }).unwrap();
    let p1_texts: Vec<&str> = p1.items.iter().filter_map(|i| match i { Item::Line(l) => Some(l.text.as_str()), _ => None }).collect();
    // 2 complete turns (turns 5 and 6) including all 80 deltas each, stopping cleanly at turn 5's prompt.
    assert!(p1_texts.first().unwrap().contains("\"p5\""));
    assert!(p1_texts.iter().any(|t| t.contains("r6.79")));
    assert!(!p1_texts.iter().any(|t| t.contains("\"p4\"")));
    assert!(tx.hole().is_some());
}

/// A small scan budget (below the 256 KiB read chunk) must fill lines up to
/// its scan budget rather than stopping after 1 line because the first chunk
/// prefetch exceeded `budget.scan`.
#[test]
fn journal_small_scan_budget_fills_multiple_lines_up_and_down() {
    use std::fmt::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small-budget.jsonl");
    let mut body = String::new();
    let mut seq = 0usize;
    for turn in 1..=6 {
        seq += 1;
        let _ = writeln!(
            body,
            "{{\"in\":{{\"id\":\"session/prompt:{turn}\",\"method\":\"session/prompt\",\"params\":{{\"prompt\":[{{\"type\":\"text\",\"text\":\"p{turn}\"}}]}}}},\"seq\":{seq},\"t\":1.0}}"
        );
        for d in 0..80 {
            seq += 1;
            let _ = writeln!(
                body,
                "{{\"out\":{{\"method\":\"session/update\",\"params\":{{\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"r{turn}.{d} \"}}}}}}}},\"seq\":{seq},\"t\":1.0}}"
            );
        }
        seq += 1;
        let _ = writeln!(
            body,
            "{{\"out\":{{\"id\":\"session/prompt:{turn}\",\"result\":{{\"stopReason\":\"end_turn\"}}}},\"seq\":{seq},\"t\":1.0}}"
        );
    }
    let expected: Vec<&str> = body.lines().collect();
    std::fs::write(&path, &body).unwrap();

    for scan in [4 << 10, 64 << 10] {
        for direction in [Direction::Up, Direction::Down] {
            let (mut tx, tok) = Transcript::open_with(
                &[Log { path: path.clone(), end: None }],
                1,
                romacs_vm::agent_log::Format::Journal,
            )
            .unwrap();
            let tok = tok.unwrap();
            let budget = Budget { lines: 10, bytes: 64 << 10, scan };
            let first = tx.fill(tok, direction, budget).unwrap();
            let first_lines = first.items.iter().filter(|i| matches!(i, Item::Line(_))).count();
            assert!(
                first_lines > 10,
                "scan={scan} direction={direction:?}: expected >10 lines on first page, got {first_lines} (scanned={})",
                first.scanned
            );
            assert!(
                first.scanned <= scan.saturating_mul(2),
                "scan={scan} direction={direction:?}: read {} without bounding prefetch to scan budget",
                first.scanned
            );
            // Paging through the rest collects every line in exact file order without loss or duplicates.
            let mut all = first.items.clone();
            let mut next = hole(&first);
            while let Some(t) = next {
                let page = tx.fill(t, direction, budget).unwrap();
                all.extend(page.items.iter().cloned());
                next = hole(&page);
            }
            let collected: Vec<String> = placed(all)
                .items
                .into_iter()
                .filter_map(|i| match i { Item::Line(l) => Some(l.text), _ => None })
                .collect();
            assert_eq!(collected, expected, "scan={scan} direction={direction:?}");
        }
    }
}
