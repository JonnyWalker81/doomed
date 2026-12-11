//! The structural query compiler and matcher for tree-sitter grammars.
mod analysis;
mod compile;
mod execute;
mod ffi;
mod model;

use super::native::{Generation, Language, Node};
use crate::quit::NativeStop;
use ffi::{CCursor, CGrammar};
use model::{ErrorKind, Predicate, Program, query_index};

pub(crate) use analysis::GrammarGraphs;

/// A grammar's immutable structural query and predicate operands.
#[derive(PartialEq)]
pub(crate) struct Query(Program);

/// One operand of a pattern's predicates, or the end of a predicate clause.
pub(crate) enum PredicateStep<'a> {
    Capture(u32),
    String(&'a [u8]),
    Done,
}

/// A matched pattern and its ordered captures.
pub(crate) type Match = execute::Match<Node>;

#[derive(Debug)]
pub(crate) struct InvalidQueryNode;

impl Query {
    /// Compile grammar query SOURCE and keep its error's byte offset and
    /// kind, its analysis scanning the grammar for this query alone.
    #[cfg(test)]
    pub(crate) fn new(language: &Language, source: &[u8]) -> Result<Self, (u32, &'static str)> {
        Self::from_source(language, source, None)
    }

    /// Compile grammar query SOURCE, as `new` does, analysed against
    /// GRAPHS, LANGUAGE's own, which every query compiled for LANGUAGE
    /// shares (`query_memo`).
    pub(crate) fn new_sharing(
        language: &Language,
        source: &[u8],
        graphs: &mut GrammarGraphs,
    ) -> Result<Self, (u32, &'static str)> {
        Self::from_source(language, source, Some(graphs))
    }

    /// Whether SOURCE compiles for LANGUAGE to the same program, or the same
    /// error, with GRAPHS as without.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn sharing_agrees(language: &Language, source: &[u8], graphs: &mut GrammarGraphs) -> bool {
        if !Self::readable(language) {
            return true;
        }
        let grammar = CGrammar::new(language.binding());
        // REENTRY(compile, clean): the tree-sitter compiler uses only query bytes and grammar tables
        let shared = compile::compile(source, &grammar, Some(graphs));
        // REENTRY(compile, clean): the tree-sitter compiler uses only query bytes and grammar tables
        shared == compile::compile(source, &grammar, None)
    }

    /// What compiling JOINED gives, made from PARTS, each a query compiled
    /// for one grammar and its text's length: JOINED is their texts in
    /// order, each followed by a newline (`compile::join`).
    pub(crate) fn join(joined: &[u8], parts: &[(&Self, usize)]) -> Self {
        let parts: Vec<_> = parts.iter().map(|&(query, len)| (&query.0, len)).collect();
        Self(compile::join(joined, &parts))
    }

    /// Whether the adapter can read LANGUAGE's tables: an ABI this runtime takes.
    fn readable(language: &Language) -> bool {
        let expected =
            crate::treesit::native::MIN_ABI_VERSION..=crate::treesit::native::ABI_VERSION;
        expected.contains(&language.abi_version())
    }

    fn from_source(
        language: &Language,
        source: &[u8],
        graphs: Option<&mut GrammarGraphs>,
    ) -> Result<Self, (u32, &'static str)> {
        if !Self::readable(language) {
            return Err((0, "Unknown error"));
        }
        let grammar = CGrammar::new(language.binding());
        // REENTRY(compile, clean): the tree-sitter compiler uses only query bytes and grammar tables
        compile::compile(source, &grammar, graphs)
            .map(Self)
            .map_err(|error| {
                let message = match error.kind {
                    ErrorKind::Syntax => "Syntax error at",
                    ErrorKind::NodeType => "Node type error at",
                    ErrorKind::Field => "Field error at",
                    ErrorKind::Capture => "Capture error at",
                    ErrorKind::Structure => "Structure error at",
                };
                (query_index(error.offset), message)
            })
    }

    pub(crate) fn pattern_count(&self) -> u32 {
        query_index(self.0.patterns.len())
    }

    #[cfg(test)]
    pub(crate) fn capture_count(&self) -> u32 {
        query_index(self.0.names.len())
    }

    pub(crate) fn capture_name(&self, index: u32) -> &[u8] {
        self.0.names.get(index as usize).map_or(&[], Box::as_ref)
    }

    pub(crate) fn predicates(&self, pattern: u32) -> impl Iterator<Item = PredicateStep<'_>> {
        let range = self.0.patterns[pattern as usize].predicates.clone();
        self.0.predicates[range]
            .iter()
            .map(|predicate| match *predicate {
                Predicate::Capture(index) => PredicateStep::Capture(index),
                Predicate::String(index) => PredicateStep::String(&self.0.operands[index as usize]),
                Predicate::Done => PredicateStep::Done,
            })
    }

    /// Run this query at NODE in TREE, discarding partial matches on STOP.
    pub(crate) fn matches(
        &self,
        tree: &Generation,
        node: Node,
        range: (u32, u32),
        stop: &NativeStop,
    ) -> Result<Option<Vec<Match>>, InvalidQueryNode> {
        self.try_matches_in(tree.binding(), node, range, stop)
    }

    #[cfg(test)]
    pub(in crate::treesit) fn matches_in(
        &self,
        tree: &tree_sitter::Tree,
        node: Node,
        range: (u32, u32),
        stop: &NativeStop,
    ) -> Option<Vec<Match>> {
        self.try_matches_in(tree, node, range, stop)
            .expect("node belongs to the oracle tree")
    }

    fn try_matches_in(
        &self,
        tree: &tree_sitter::Tree,
        node: Node,
        range: (u32, u32),
        stop: &NativeStop,
    ) -> Result<Option<Vec<Match>>, InvalidQueryNode> {
        let cursor = CCursor::for_node(tree, node)?;
        let mut due = || stop.due();
        let poll = stop.armed().then_some(&mut due as &mut dyn FnMut() -> bool);
        Ok(execute::matches(&self.0, cursor, range, poll, Node::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_tree(source: &str) -> (tree_sitter::Language, tree_sitter::Tree) {
        let json = romacs_grammars::BUNDLED
            .iter()
            .find(|grammar| grammar.name == "json")
            .expect("bundled JSON");
        let language = tree_sitter::Language::new(json.language);
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).expect("JSON grammar");
        let tree = parser.parse(source, None).expect("JSON tree");
        (language, tree)
    }

    fn matches(source: &str, query: &str) -> Vec<(u32, Vec<u32>)> {
        let (language, tree) = json_tree(source);
        let grammar = CGrammar::new(&language);
        let query = compile::compile(query.as_bytes(), &grammar, None).expect("valid query");
        let cursor = CCursor::for_node(&tree, Node::from(tree.root_node())).expect("root cursor");
        execute::matches(&query, cursor, (0, 0), None, std::convert::identity)
            .expect("unstopped scan")
            .into_iter()
            .map(|found| {
                (
                    found.pattern,
                    found.captures.into_iter().map(|(_, id)| id).collect(),
                )
            })
            .collect()
    }

    /// PARTS compiled alone and joined, as `compile::join` joins them, and
    /// their texts joined and compiled: the same program, which is given.
    fn assert_joins(parts: &[&str]) -> Program {
        let (language, _) = json_tree("1");
        let grammar = CGrammar::new(&language);
        let joined: String = parts.iter().flat_map(|part| [*part, "\n"]).collect();
        let alone: Vec<_> = parts
            .iter()
            .map(|part| compile::compile(part.as_bytes(), &grammar, None).expect("a valid part"))
            .collect();
        let pieces: Vec<_> = alone.iter().zip(parts).map(|(program, part)| (program, part.len())).collect();
        let whole = compile::compile(joined.as_bytes(), &grammar, None).expect("a valid whole");
        assert_eq!(compile::join(joined.as_bytes(), &pieces), whole, "joining {joined:?}");
        whole
    }

    #[test]
    fn parts_join_to_what_their_joined_text_compiles_to() {
        assert_joins(&["(number) @n"]);
        assert_joins(&["", "  ; nothing but a comment"]);
        let whole = assert_joins(&[
            "; a leading comment\n(pair key: (string) @key value: (number) @value)",
            "",
            "  ; nothing but a comment",
            "((string) @value (#match? @value \"^a\")) ; a comment at the end",
            "(pair !key (number) @number) @pair",
            "((pair) @first . (pair) @second (#eq? @first @second))",
            "[(number)+ (string)]* @item\n\n",
            "(object (pair) @pair (#match? @pair \"^a\"))",
        ]);
        assert!(!whole.repetitions.is_empty(), "a pattern of siblings has repetitions");
        assert!(!whole.absent.is_empty(), "a negated field is kept");
        assert!(whole.predicates.len() > 8, "predicates are kept");
        assert!(whole.names.len() < 10, "captures are numbered by name");
    }

    #[test]
    fn query_rejects_a_node_from_another_tree() {
        let (language, tree) = json_tree("1");
        let (_, other) = json_tree("2");
        let node = Node::from(other.root_node());
        let query =
            Query(compile::compile(b"(number) @n", &CGrammar::new(&language), None).expect("query"));
        assert!(
            query
                .try_matches_in(&tree, node, (0, 0), &NativeStop::never())
                .is_err()
        );
    }

    #[test]
    fn wildcard_root_respects_negated_fields() {
        let source = r#"{"k": 1}"#;
        assert!(matches(source, "(pair !key (number) @number) @parent").is_empty());
        assert!(matches(source, "(_ !key (number) @number) @parent").is_empty());
        assert_eq!(
            matches("[1]", "(_ !key (number) @number) @parent"),
            [(0, vec![1, 0])]
        );
    }

    #[test]
    fn all_four_captures_survive_plain_grouped_alternating_and_indexed_roots() {
        let source = r#"{"k": 1}"#;
        assert_eq!(
            matches(source, "(number) @a @b @c @d"),
            [(0, vec![0, 1, 2, 3])]
        );
        assert_eq!(
            matches(source, "((number) @a @b @c @d)"),
            [(0, vec![0, 1, 2, 3])]
        );
        assert_eq!(
            matches("[1]", "[(number) (string)] @a @b @c @d"),
            [(0, vec![0, 1, 2, 3])]
        );
        assert_eq!(
            matches(source, "(_ (number)) @a @b @c @d"),
            [(0, vec![0, 1, 2, 3])]
        );
    }

    #[test]
    fn pattern_start_beyond_65535_steps_is_matched() {
        let query = "(number) @n\n".repeat(32_768) + "(true) @end";
        assert_eq!(matches("true", &query), [(32768, vec![1])]);
    }

    #[test]
    fn a_query_that_finds_nothing_can_stop_and_start_again() {
        let source = format!("[{}0]", "1,".repeat(4096));
        let (language, tree) = json_tree(&source);
        let root = Node::from(tree.root_node());
        let query = compile::compile(b"(string) @s", &CGrammar::new(&language), None).expect("query");
        let mut polls = 0;
        let mut stop = || {
            polls += 1;
            polls == 2
        };
        let cursor = || CCursor::for_node(&tree, root).expect("root cursor");
        assert!(
            execute::matches(
                &query,
                cursor(),
                (0, u32::MAX),
                Some(&mut stop),
                std::convert::identity
            )
            .is_none()
        );
        assert_eq!(polls, 2);
        assert!(
            execute::matches(
                &query,
                cursor(),
                (0, u32::MAX),
                None,
                std::convert::identity
            )
            .expect("unstopped query")
            .is_empty()
        );
    }
}
