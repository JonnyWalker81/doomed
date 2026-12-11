//! Dictionaries: a language's hunspell files, and a loaded
//! dictionary with the script its words are written in, so a word is only
//! asked of dictionaries of its own script.

use std::path::{Path, PathBuf};
use unicode_script::{Script, UnicodeScript};

/// A language's hunspell files, and the personal word list kept for it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, romacs_snapshot::Snapshot)]
pub struct Language {
    pub name: String,
    pub aff: PathBuf,
    pub dic: PathBuf,
    pub personal: Option<PathBuf>,
}

/// The script of WORD: that of its first letter with one.
#[must_use]
pub fn script_of(word: &str) -> Option<Script> {
    word.chars().map(|c| c.script()).find(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown))
}

/// A loaded dictionary.
pub struct Dictionary {
    pub name: String,
    pub script: Option<Script>,
    words: spellbook::Dictionary,
}

impl std::fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dictionary").field("name", &self.name).field("script", &self.script).finish_non_exhaustive()
    }
}

/// The script most of the first entries of DIC are written in.
fn dic_script(dic: &str) -> Option<Script> {
    let mut counts: Vec<(Script, usize)> = Vec::new();
    for script in dic.lines().skip(1).take(2000).filter_map(script_of) {
        match counts.iter_mut().find(|(s, _)| *s == script) {
            Some((_, n)) => *n += 1,
            None => counts.push((script, 1)),
        }
    }
    counts.into_iter().max_by_key(|&(_, n)| n).map(|(s, _)| s)
}

impl Dictionary {
    /// NAME's dictionary from the texts of its `.aff` and `.dic` files.
    ///
    /// # Errors
    /// What spellbook finds wrong with them, after NAME.
    pub fn parse(name: &str, aff: &str, dic: &str) -> Result<Dictionary, String> {
        let words = spellbook::Dictionary::new(aff, dic).map_err(|e| format!("{name}: {e}"))?;
        Ok(Dictionary { name: name.to_owned(), script: dic_script(dic), words })
    }

    /// LANGUAGE's dictionary read from its files, with its personal words.
    ///
    /// # Errors
    /// A file that cannot be read, or a dictionary that does not parse.
    pub fn load(language: &Language) -> Result<Dictionary, String> {
        let read = |path: &Path| {
            // HOST(std::fs, pure): read hunspell dictionary files on the spell worker thread
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let mut dictionary = Self::parse(&language.name, &read(&language.aff)?, &read(&language.dic)?)?;
        let personal = language.personal.as_deref().filter(|p| {
            // HOST(Path::exists, pure): check whether a personal hunspell dictionary exists
            p.exists()
        });
        if let Some(personal) = personal {
            read(personal)?.lines().map(str::trim).filter(|w| !w.is_empty()).for_each(|w| dictionary.add(w));
        }
        Ok(dictionary)
    }

    /// Whether WORD is spelled right.
    #[must_use]
    pub fn check(&self, word: &str) -> bool {
        self.words.check(word)
    }

    /// Accept WORD from now on, as a personal dictionary line (`word` or
    /// `word/FLAGS`). A line whose flags do not parse is taken whole. A
    /// typographic apostrophe is added as `'` too, which is how a
    /// dictionary's `ICONV` asks for it.
    pub fn add(&mut self, word: &str) {
        let plain = word.replace(['\u{2019}', '\u{02BC}'], "'");
        for line in std::iter::once(word).chain((plain != word).then_some(plain.as_str())) {
            if self.words.add(line).is_err() {
                let _ = self.words.add(line.split('/').next().unwrap_or(line));
            }
        }
    }

    /// Suggestions for WORD: the fast pass, or with N-GRAMS the slow one too.
    pub fn suggest(&self, word: &str, ngrams: bool, out: &mut Vec<String>) {
        self.words.suggester().with_ngram_suggestions(ngrams).suggest(word, out);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn english() -> Dictionary {
        let aff = "SET UTF-8\nTRY esianrtolcdugmphbyfvkwz'\nSFX S Y 1\nSFX S 0 s .\n";
        Dictionary::parse("en", aff, "5\nhello\nworld/S\nspell\nchecker/S\nthe\n").expect("en parses")
    }

    pub(crate) fn greek() -> Dictionary {
        let aff = "SET UTF-8\nICONV 1\nICONV ά ά\n";
        Dictionary::parse("el", aff, "4\nλόγος\nκαὶ\nἀγάπη\nἀπ'\n").expect("el parses")
    }

    #[test]
    fn dictionaries_know_their_script() {
        assert_eq!(english().script, Some(Script::Latin));
        assert_eq!(greek().script, Some(Script::Greek));
        assert_eq!(script_of("“λόγος”"), Some(Script::Greek));
    }

    #[test]
    fn checks_affixes_and_added_words() {
        let mut en = english();
        assert!(en.check("worlds") && en.check("Hello") && !en.check("helo"));
        en.add("Romacs");
        assert!(en.check("Romacs"));
        let mut curly = Dictionary::parse("en", "SET UTF-8\nICONV 1\nICONV ’ '\n", "1\nhello\n").expect("parses");
        curly.add("Zavrek’s");
        assert!(curly.check("Zavrek’s") && curly.check("Zavrek's"));
    }
}
