//! `sort_faces` sorts once for each family and set of faces covering a
//! character. Each test runs again in a child: Fontconfig takes its
//! configuration and its default languages from the environment once, when
//! it starts.

use super::*;
use std::process::{Child, Command, Stdio};

/// In a child, what it runs for: a language (`FC_LANG`, "" for the
/// inherited locale) or `MEMO`.
const CHILD: &str = "ROMACS_SORT_TEST_CHILD";
const MEMO: &str = "memo";

/// The languages compared: the inherited locale's, then explicit ones. The
/// pattern's languages decide which face Fontconfig's language pass favours.
const LANGS: [&str; 4] = ["", "en-us", "ja", "el"];

/// A character no font has.
const NONE: char = '\u{10FFFD}';

/// This module's test NAME, as the child's `--exact` selects it.
fn own(name: &str) -> String {
    format!("{}::{name}", module_path!().split_once("::").expect("a crate path").1)
}

/// TEST again in a child whose environment adds ENV, CHILD among it.
fn spawn(test: &str, env: &[(&str, &std::ffi::OsStr)]) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .envs(env.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// The child's output, or why it did not run its one test to a pass.
fn finish(child: Child) -> Result<String, String> {
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() && stdout.contains("test result: ok. 1 passed") {
        Ok(stdout)
    } else {
        Err(format!("{stdout}{}", String::from_utf8_lossy(&output.stderr)))
    }
}

/// Braille whole, and a spread of what a primary font lacks: emoji, CJK,
/// Greek, Cyrillic, box drawing, mathematical operators, other scripts,
/// Private Use Area icons, Latin, and a character no font has.
fn sample() -> Vec<char> {
    let ranges: [(u32, u32, usize); 8] = [
        (0x2800, 0x28FF, 1), // Braille Patterns
        (0x1F600, 0x1F64F, 1), // Emoticons
        (0x4E00, 0x4E3F, 4), // CJK Unified Ideographs
        (0x0391, 0x03C9, 1), // Greek
        (0x0410, 0x044F, 2), // Cyrillic
        (0x2500, 0x257F, 2), // Box Drawing
        (0x2200, 0x22FF, 4), // Mathematical Operators
        (0x3041, 0x3096, 8), // Hiragana
    ];
    let spread = ranges.into_iter().flat_map(|(from, to, step)| (from..=to).step_by(step));
    let singles = [0x2764, 0x1F44D, 0x1F680, 0x1F9D1, 0x6587, 0x5B57, 0x30A2, 0xD55C, 0x0628, 0x05D0, 0x0915, 0x0E01,
                   0xE0A0, 0xE5FA, 0xF015, 0xF0A0, u32::from('A'), u32::from('é'), u32::from('ß'), u32::from('Ł'), u32::from(NONE)];
    spread.chain(singles).filter_map(char::from_u32).collect()
}

/// The families compared: the generic ones, what they match, the bare
/// VM's Liberation Mono, and the default face's Iosevka, registered as the
/// GUI registers it.
fn families() -> Vec<String> {
    let named = ["monospace", "sans-serif", "Iosevka", "Liberation Mono"].map(str::to_owned);
    let matched = ["monospace", "sans-serif"].into_iter().filter_map(match_family);
    let mut families: Vec<String> = vec![];
    for family in named.into_iter().chain(matched) {
        if !families.contains(&family) {
            families.push(family);
        }
    }
    families
}

/// Each face's family and file, for a report.
fn names(faces: &[ListedFace]) -> Vec<String> {
    faces.iter().take(4).map(|face| format!("{} ({})", face.family, face.file)).collect()
}

/// What one family's comparison found.
struct Compared {
    covered: usize,
    sorts: usize,
    differences: Vec<String>,
}

/// For each of FAMILIES and each character of SAMPLE, `sort_faces`' answer
/// against the character's own sort, all in one generation.
fn compare(families: &[String], sample: &[char]) -> Vec<Compared> {
    let mut state = serialize();
    state.prepare().expect("Fontconfig");
    let generation = state.generation;
    let compared = families.iter().map(|family| {
        let answers: Vec<_> = sample.iter().map(|&ch| state.sorted(family, ch).expect("a sort")).collect();
        let config = state.config.as_ref().expect("Fontconfig");
        let differences = sample.iter().zip(&answers).filter_map(|(&ch, answer)| {
            let sorted = sort_faces_inner(config, family, ch).expect("a sort");
            (*sorted != **answer).then(|| format!("{family} U+{:04X}: sorted {:?}, answered {:?}",
                                                  u32::from(ch), names(&sorted), names(answer)))
        }).collect();
        let covered = answers.iter().filter(|faces| !faces.is_empty()).count();
        Compared { covered, sorts: state.sorts.1[family].len(), differences }
    }).collect();
    state.prepare().expect("Fontconfig");
    assert_eq!(state.generation, generation, "the catalog moved during the comparison");
    compared
}

fn compare_in_child(lang: &str) {
    for file in romacs_test_fonts::bundled_iosevka() {
        assert!(crate::register_font_file(&file), "Fontconfig refused {file:?}");
    }
    let (families, sample) = (families(), sample());
    let faces = {
        let mut state = serialize();
        fc::config_faces(state.prepare().expect("Fontconfig")).count()
    };
    let compared = compare(&families, &sample);
    for (family, Compared { covered, sorts, differences }) in families.iter().zip(&compared) {
        println!("FC_LANG={lang:?} {family}: {faces} faces, {covered} of {} characters covered, {sorts} sorts, {} differ",
                 sample.len(), differences.len());
        assert!(faces > 4, "only {faces} faces");
        assert!(*covered > sample.len() / 2, "{family}: only {covered} characters covered");
        assert!(*sorts < sample.len() / 4, "{family}: {sorts} sorts for {} characters", sample.len());
    }
    let differences: Vec<_> = compared.into_iter().flat_map(|compared| compared.differences).collect();
    assert!(differences.is_empty(), "{} differ under FC_LANG={lang:?}:\n{}", differences.len(), differences.join("\n"));
    assert!(sort_faces("monospace", NONE).is_empty(), "a face has U+10FFFD");
}

/// Under each of LANGS, every character of the sample gets the faces, in
/// the order, that a sort with that character required gives.
#[test]
fn a_sort_answers_every_character_with_the_same_covering_faces() {
    if let Some(lang) = std::env::var_os(CHILD) {
        return compare_in_child(&lang.to_string_lossy());
    }
    let test = own("a_sort_answers_every_character_with_the_same_covering_faces");
    let children: Vec<_> = LANGS.iter().map(|lang| {
        let mut env = vec![(CHILD, std::ffi::OsStr::new(lang))];
        if !lang.is_empty() {
            env.push(("FC_LANG", std::ffi::OsStr::new(lang)));
        }
        (lang, spawn(&test, &env))
    }).collect();
    let failed: Vec<_> = children.into_iter().filter_map(|(lang, child)| match finish(child) {
        Ok(stdout) => {
            println!("{stdout}");
            None
        }
        Err(output) => Some(format!("FC_LANG={lang:?}: {output}")),
    }).collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The families `sort_faces` answers for, each with how many sorts it
/// keeps, and the generation they were sorted in.
fn kept() -> (u64, Vec<(String, usize)>) {
    let state = serialize();
    let (sorted_in, sorts) = &state.sorts;
    (*sorted_in, sorts.iter().map(|(family, by_covering)| (family.clone(), by_covering.len())).collect())
}

/// A font file registered moves the catalog's generation, and the sorts of
/// the one before are dropped at the next question.
#[test]
fn a_registered_font_drops_the_sorts() {
    let [regular, bold, ..] = romacs_test_fonts::bundled_iosevka();
    if std::env::var_os(CHILD).is_some() {
        let files = |faces: &[ListedFace]| faces.iter().map(|face| face.file.clone()).collect::<Vec<_>>();
        let name = |path: &std::path::Path| path.to_string_lossy().into_owned();
        assert!(crate::register_font_file(&regular));
        assert_eq!(files(&sort_faces("Iosevka", 'A')), [name(&regular)]);
        assert!(sort_faces("Iosevka", NONE).is_empty());
        let first = generation().expect("Fontconfig");
        assert_eq!(kept(), (first, vec![("Iosevka".to_owned(), 2)]), "a sort for 'A' and one for no face");
        assert!(crate::register_font_file(&bold));
        let second = generation().expect("Fontconfig");
        assert_ne!(second, first);
        assert_eq!(files(&sort_faces("Iosevka", 'A')), [name(&regular), name(&bold)]);
        assert_eq!(kept(), (second, vec![("Iosevka".to_owned(), 1)]), "the first generation's sorts are gone");
        return;
    }
    let root = std::env::temp_dir().join(format!("romacs-sort-memo-{}", std::process::id()));
    let config = romacs_test_fonts::isolated_fontconfig(&root, &[]).unwrap();
    let child = spawn(&own("a_registered_font_drops_the_sorts"),
                      &[(CHILD, std::ffi::OsStr::new(MEMO)), ("FONTCONFIG_FILE", config.as_os_str())]);
    let result = finish(child);
    let _ = std::fs::remove_dir_all(&root);
    result.unwrap();
}
