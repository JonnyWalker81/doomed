//! The checking thread: one per process, holding every dictionary it has
//! loaded, so a language switch costs no load and the command loop never
//! waits on one. Requests arrive over a channel; each answer goes to the
//! requester's own receiver, and a check's arrival calls its WAKE.

use super::check::{misspelled, suggest};
use super::dict::{Dictionary, Language, script_of};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Called on the thread once a check's answer is sent.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A check: SPANS' texts against LANGUAGES.
pub struct Job {
    pub languages: Vec<Language>,
    pub spans: Vec<String>,
}

/// A check's answer: for each span, its misspelled character ranges, and
/// the languages that failed to load, with why.
#[derive(Debug, Default, PartialEq, Eq, romacs_snapshot::Snapshot)]
pub struct Checked {
    pub errors: Vec<Vec<Range<usize>>>,
    pub problems: Vec<String>,
}

/// Where a check's answer is put, once: plain data, so a text holding the
/// slot of a check out is still data a world image may copy.
// CELL(Plain): spell check answer slot holding plain character ranges, no Lisp value
pub type SpellAnswer = Arc<Mutex<Option<Checked>>>;

fn put(answer: &SpellAnswer, checked: Checked) {
    if let Ok(mut slot) = answer.lock() { *slot = Some(checked); }
}

/// The answer in ANSWER, if it arrived.
#[must_use]
pub fn take(answer: &SpellAnswer) -> Option<Checked> {
    answer.lock().ok().and_then(|mut slot| slot.take())
}

// CELL(Plain): worker request carrying a SpellAnswer slot, no Lisp value
enum Request {
    Check { job: Job, answer: SpellAnswer, wake: Option<Wake> },
    Suggest { languages: Vec<Language>, word: String, reply: Sender<Vec<String>> },
    Accept { word: String },
}

/// What the thread holds: its dictionaries, and the words accepted this
/// session, given to each dictionary it loads later.
#[derive(Default)]
struct Worker {
    loaded: HashMap<Language, Result<Dictionary, String>>,
    session: Vec<String>,
}

impl Worker {
    /// LANGUAGES' dictionaries, loading those not loaded, and the problems
    /// of those that failed.
    fn dictionaries(&mut self, languages: &[Language]) -> (Vec<&Dictionary>, Vec<String>) {
        for language in languages {
            if !self.loaded.contains_key(language) {
                let mut loaded = Dictionary::load(language);
                if let Ok(d) = &mut loaded {
                    let script = d.script;
                    self.session.iter().filter(|w| script_of(w) == script).for_each(|w| d.add(w));
                }
                self.loaded.insert(language.clone(), loaded);
            }
        }
        let mut found = Vec::new();
        let mut problems = Vec::new();
        for language in languages {
            match self.loaded.get(language) {
                Some(Ok(d)) => found.push(d),
                Some(Err(e)) => problems.push(e.clone()),
                None => {}
            }
        }
        (found, problems)
    }

    fn serve(&mut self, request: Request) {
        match request {
            Request::Check { job, answer, wake } => {
                // A check always answers, so no text waits for ever: a
                // panic in a dictionary answers with nothing flagged.
                let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let (dicts, problems) = self.dictionaries(&job.languages);
                    Checked { errors: job.spans.iter().map(|text| misspelled(&dicts, text)).collect(), problems }
                })).unwrap_or_default();
                put(&answer, checked);
                if let Some(wake) = wake { wake(); }
            }
            Request::Suggest { languages, word, reply } => {
                let (dicts, _) = self.dictionaries(&languages);
                let _ = reply.send(suggest(&dicts, &word));
            }
            Request::Accept { word } => {
                let script = script_of(&word);
                self.loaded.values_mut().flatten().filter(|d| d.script == script).for_each(|d| d.add(&word));
                self.session.push(word);
            }
        }
    }
}

/// The thread's request channel, started on first use.
fn requests() -> &'static Sender<Request> {
    static REQUESTS: OnceLock<Sender<Request>> = OnceLock::new();
    REQUESTS.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Request>();
        // HOST(acquisition): spawn the process-wide background spell-checking thread
        let spawned = std::thread::Builder::new().name("spell".into()).spawn(move || {
            let mut worker = Worker::default();
            for request in receiver {
                worker.serve(request);
            }
        });
        // A thread that cannot start drops the receiver: every request
        // then finds its answer channel closed, and nothing is flagged.
        drop(spawned);
        sender
    })
}

/// Check JOB on the thread; WAKE, if any, is called once the answer is in
/// the slot returned. With the thread gone, it answers at once, flagging
/// nothing.
#[must_use]
pub fn check(job: Job, wake: Option<Wake>) -> SpellAnswer {
    let answer = SpellAnswer::default();
    let request = Request::Check { job, answer: answer.clone(), wake };
    if requests().send(request).is_err() { put(&answer, Checked::default()); }
    answer
}

/// Suggestions for WORD from LANGUAGES, computed on the thread.
#[must_use]
pub fn suggestions(languages: Vec<Language>, word: String) -> Receiver<Vec<String>> {
    let (reply, answer) = mpsc::channel();
    let _ = requests().send(Request::Suggest { languages, word, reply });
    answer
}

/// How many words were accepted this session: a text whose marks predate
/// the latest accept checks again.
static ACCEPTED: AtomicU64 = AtomicU64::new(0);

/// Accept WORD for the rest of the session, in every dictionary of its
/// script, loaded or still to load. A check sent after this sees it.
pub fn accept(word: String) {
    let _ = requests().send(Request::Accept { word });
    ACCEPTED.fetch_add(1, Ordering::Relaxed);
}

/// The count of words accepted so far (`accept`).
#[must_use]
pub fn accepted() -> u64 {
    ACCEPTED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(dir: &std::path::Path) -> Language {
        std::fs::write(dir.join("t.aff"), "SET UTF-8\nSFX S Y 1\nSFX S 0 s .\n").expect("aff");
        std::fs::write(dir.join("t.dic"), "2\nhello\nworld/S\n").expect("dic");
        std::fs::write(dir.join("personal"), "Romacs\n").expect("personal");
        Language { name: "t".into(), aff: dir.join("t.aff"), dic: dir.join("t.dic"), personal: Some(dir.join("personal")) }
    }

    fn wait(answer: &SpellAnswer) -> Checked {
        loop {
            if let Some(checked) = take(answer) { return checked; }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("romacs-spell-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn checks_on_the_thread_with_personal_and_session_words() {
        let dir = scratch("thread");
        let language = fixture(&dir);
        let job = |text: &str| Job { languages: vec![language.clone()], spans: vec![text.into()] };
        let answer = wait(&check(job("hello Romacs wrld zork"), None));
        assert_eq!(answer.errors, [vec![13..17, 18..22]]);
        accept("zork".into());
        let answer = wait(&check(job("zork worlds"), None));
        assert_eq!(answer.errors, [Vec::<Range<usize>>::new()]);
        let first = suggestions(vec![language], "helo".into()).recv().expect("suggestions");
        assert_eq!(first.first().map(String::as_str), Some("hello"));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_missing_language_is_a_problem_not_a_flag() {
        let missing = Language { name: "xx".into(), aff: "/nonexistent/xx.aff".into(), dic: "/nonexistent/xx.dic".into(), personal: None };
        let answer = wait(&check(Job { languages: vec![missing], spans: vec!["anything".into()] }, None));
        assert_eq!(answer.errors, [Vec::<Range<usize>>::new()]);
        assert_eq!(answer.problems.len(), 1);
    }
}
