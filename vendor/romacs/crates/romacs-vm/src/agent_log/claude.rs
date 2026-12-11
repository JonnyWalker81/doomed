//! A line of Claude Code's project transcript (`CONFIG/projects/SLUG/ID.jsonl`),
//! read for what a page needs of it: whether the chat shows it, the tool
//! calls it makes or answers, whether it begins a turn, and its
//! `uuid`/`parentUuid` link, which tells a seam.  What it says is the Lisp
//! adapter's to read (`romacs-agent-claude-history--events`).

use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    User,
    Assistant,
    /// A streaming delta line in a Romacs journal: shown, adds bytes, does
    /// not consume the turn-line budget.
    Delta,
    /// A tool's or hook's progress: never the line a conversation goes on
    /// from (the installed CLI's `isChainParticipant` is `type !==
    /// "progress"`), but older logs name it as a parent, so it joins the
    /// window as a tool's result does.
    Progress,
    /// A compaction's boundary (`system`, `compact_boundary`): what is
    /// above it was summarized.
    Boundary,
    /// Anything else: other system lines, attachments, snapshots.
    Other,
}

/// What a page needs of one transcript line.
#[derive(Debug)]
pub(crate) struct Record {
    pub kind: Kind,
    pub uuid: Option<String>,
    /// The line before it in its conversation, by `parentUuid`.
    pub parent: Option<String>,
    pub sidechain: bool,
    pub meta: bool,
    /// The ids of the tool calls an assistant line makes.
    pub calls: Vec<String>,
    /// The ids of the calls a user line returns the results of.
    pub results: Vec<String>,
    /// Whether it begins a turn: a prompt typed, or what came from
    /// elsewhere (`romacs-agent-claude-history--turn-start`).  Only where
    /// a page may end depends on it.
    pub prompt: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    #[serde(rename = "type")]
    kind: Option<String>,
    subtype: Option<String>,
    uuid: Option<String>,
    parent_uuid: Option<String>,
    is_sidechain: Option<bool>,
    is_meta: Option<bool>,
    is_compact_summary: Option<bool>,
    message: Option<RawMessage>,
}

#[derive(Deserialize)]
struct RawMessage {
    content: Option<Value>,
}

impl Record {
    /// The record of a transcript line's BYTES for FORMAT, or None for what is
    /// not a JSON object.
    pub fn parse_for(format: super::Format, bytes: &[u8]) -> Option<Record> {
        match format {
            super::Format::Claude => Self::parse(bytes),
            super::Format::Codex => Self::parse_codex(bytes),
            super::Format::Journal => Self::parse_journal(bytes),
        }
    }

    /// The record of a Romacs `journal.jsonl` wire record's BYTES.
    pub fn parse_journal(bytes: &[u8]) -> Option<Record> {
        let obj: Value = serde_json::from_slice(bytes).ok()?;
        let map = obj.as_object()?;
        let (kind, prompt) = if let Some(inp) = map.get("in").filter(|v| v.is_object()) {
            let method = inp.get("method").and_then(Value::as_str);
            let prompt = matches!(method, Some("turn/start" | "session/prompt"))
                || (inp.get("type").and_then(Value::as_str) == Some("user")
                    && inp.pointer("/message/content").is_some_and(begins_turn));
            (Kind::User, prompt)
        } else if let Some(out) = map.get("out").filter(|v| v.is_object()) {
            let method = out.get("method").and_then(Value::as_str);
            let update = out.pointer("/params/update/sessionUpdate").and_then(Value::as_str);
            let delta = matches!(
                method,
                Some(
                    "item/agentMessage/delta"
                        | "item/reasoning/summaryTextDelta"
                        | "item/reasoning/textDelta"
                        | "item/plan/delta"
                        | "item/commandExecution/outputDelta"
                        | "item/fileChange/outputDelta"
                )
            ) || matches!(update, Some("agent_message_chunk" | "agent_thought_chunk"))
                || out.get("type").and_then(Value::as_str) == Some("stream_event");
            (if delta { Kind::Delta } else { Kind::Assistant }, false)
        } else if map.contains_key("written") {
            (Kind::Delta, false)
        } else if map.contains_key("note") || map.contains_key("exit") || map.contains_key("err") {
            (Kind::Assistant, false)
        } else {
            (Kind::Other, false)
        };
        Some(Record { kind, uuid: None, parent: None, sidechain: false, meta: false, calls: Vec::new(), results: Vec::new(), prompt })
    }

    /// The record of a Codex rollout line's BYTES, or None for what is not a
    /// JSON object.
    pub fn parse_codex(bytes: &[u8]) -> Option<Record> {
        let obj: Value = serde_json::from_slice(bytes).ok()?;
        let map = obj.as_object()?;
        let outer = map.get("type").and_then(Value::as_str);
        let payload = map.get("payload").and_then(Value::as_object);
        let inner = payload.and_then(|p| p.get("type")).and_then(Value::as_str);
        let call_id = || {
            payload
                .and_then(|p| p.get("call_id"))
                .and_then(Value::as_str)
                .map(|id| vec![id.to_owned()])
                .unwrap_or_default()
        };
        let (kind, calls, results, prompt) = match (outer, inner) {
            (Some("response_item"), Some("message")) => {
                let role = payload.and_then(|p| p.get("role")).and_then(Value::as_str);
                (if role == Some("assistant") { Kind::Assistant } else { Kind::Other }, Vec::new(), Vec::new(), false)
            }
            (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
                (Kind::Assistant, call_id(), Vec::new(), false)
            }
            (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
                (Kind::User, Vec::new(), call_id(), false)
            }
            (Some("event_msg"), Some("user_message")) => {
                let text = payload.and_then(|p| p.get("message")).and_then(Value::as_str);
                (Kind::User, Vec::new(), Vec::new(), text.is_some_and(prompt_text_begins_turn))
            }
            (Some("event_msg"), Some("item_completed")) => {
                let item = payload.and_then(|p| p.get("item")).and_then(Value::as_object);
                let user_msg = item.and_then(|i| i.get("type")).and_then(Value::as_str) == Some("UserMessage");
                let prompt = user_msg && item.and_then(|i| i.get("content")).is_some_and(begins_turn);
                (if user_msg { Kind::User } else { Kind::Other }, Vec::new(), Vec::new(), prompt)
            }
            (Some("turn_context"), _)
            | (Some("response_item"), Some("local_shell_call" | "web_search_call"))
            | (Some("event_msg"), Some("task_complete" | "token_count")) => {
                (Kind::Assistant, Vec::new(), Vec::new(), false)
            }
            _ => (Kind::Other, Vec::new(), Vec::new(), false),
        };
        Some(Record { kind, uuid: None, parent: None, sidechain: false, meta: false, calls, results, prompt })
    }

    /// The record of a transcript line's BYTES, or None for what is not a
    /// JSON object.
    pub fn parse(bytes: &[u8]) -> Option<Record> {
        let raw: Raw = serde_json::from_slice(bytes).ok()?;
        let kind = match (raw.kind.as_deref(), raw.subtype.as_deref()) {
            (Some("user"), _) => Kind::User,
            (Some("assistant"), _) => Kind::Assistant,
            (Some("progress"), _) => Kind::Progress,
            (Some("system"), Some("compact_boundary")) => Kind::Boundary,
            _ => Kind::Other,
        };
        let content = raw.message.and_then(|m| m.content);
        let blocks = content.as_ref().and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        let ids = |kind: &str, key: &str| -> Vec<String> {
            blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some(kind))
                .filter_map(|b| b.get(key).and_then(Value::as_str).map(str::to_owned))
                .collect()
        };
        let calls = if kind == Kind::Assistant { ids("tool_use", "id") } else { Vec::new() };
        let results = if kind == Kind::User { ids("tool_result", "tool_use_id") } else { Vec::new() };
        let sidechain = raw.is_sidechain.unwrap_or(false);
        let meta = raw.is_meta.unwrap_or(false);
        let prompt = kind == Kind::User
            && !sidechain
            && !meta
            && !raw.is_compact_summary.unwrap_or(false)
            && content.as_ref().is_some_and(begins_turn);
        Some(Record { kind, uuid: raw.uuid, parent: raw.parent_uuid, sidechain, meta, calls, results, prompt })
    }

    /// Whether the line is one the chat shows: a message of the session's
    /// own conversation.
    pub fn shown(&self) -> bool {
        matches!(self.kind, Kind::User | Kind::Assistant | Kind::Delta) && !self.meta && !self.sidechain
    }

    /// Whether the line is a streaming delta that should not consume turn-line budget.
    pub fn is_delta(&self) -> bool {
        self.kind == Kind::Delta
    }

    /// Whether it joins the window of the link before it rather than
    /// begins one: a tool's result (results name the line that made their
    /// call, whatever was written between) or progress.
    fn joins(&self) -> bool {
        !self.results.is_empty() || self.kind == Kind::Progress
    }

    /// The line's uuid when it is in the session's own conversation's
    /// window (`Hole::above`), and whether it joins the window before it.
    pub fn link(&self) -> Option<(&str, bool)> {
        let uuid = self.uuid.as_deref().filter(|_| !self.sidechain)?;
        Some((uuid, self.joins()))
    }

    /// The parent a seam is told by: that of a line of the session's own
    /// conversation that begins a window.
    pub fn checked_parent(&self) -> Option<&str> {
        self.parent.as_deref().filter(|_| !self.sidechain && !self.joins())
    }
}

/// Whether TEXT begins a user turn (non-blank, not injected XML/instructions).
fn prompt_text_begins_turn(text: &str) -> bool {
    let text = text.trim_start();
    let incoming = text.starts_with("<task-notification>")
        || text.strip_prefix("<romacs-message").is_some_and(|rest| rest.starts_with([' ', '>']));
    incoming || (!text.is_empty() && !text.starts_with('<') && !text.starts_with("# AGENTS.md instructions"))
}

/// Whether a user message's CONTENT begins a turn: text, no tool's result,
/// that is a prompt's title or what came from elsewhere.
fn begins_turn(content: &Value) -> bool {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            if blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")) {
                return false;
            }
            blocks.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect()
        }
        _ => return false,
    };
    prompt_text_begins_turn(&text)
}

/// Whether a record too long to read is one the chat shows for FORMAT.
pub(crate) fn sniff_shown_for(format: super::Format, head: &[u8]) -> bool {
    match format {
        super::Format::Claude => sniff_shown(head),
        super::Format::Codex => sniff_shown_codex(head),
        super::Format::Journal => true,
    }
}

fn sniff_shown_codex(head: &[u8]) -> bool {
    let mut keys = Keys { text: head, at: 0, started: false };
    while let Some(Ok((key, value))) = keys.next() {
        if key == "type"
            && let Scalar::Text(kind) = value
        {
            return matches!(kind.as_str(), "response_item" | "event_msg" | "turn_context");
        }
    }
    true
}

/// Whether a record too long to read, by its first bytes HEAD, is one the
/// chat would show: its top-level `isSidechain`, `isMeta` and `type` as far
/// as HEAD has them, else the key HEAD ends in (an assistant line writes
/// `message` before `type`, an attachment line `attachment`).  What HEAD
/// does not tell is shown.
pub(crate) fn sniff_shown(head: &[u8]) -> bool {
    let mut keys = Keys { text: head, at: 0, started: false };
    let mut kind = None;
    let cut = loop {
        match keys.next() {
            Some(Ok((key, value))) => match (key.as_str(), value) {
                ("isSidechain" | "isMeta", Scalar::True) => return false,
                ("type", Scalar::Text(text)) => kind = Some(text),
                _ => {}
            },
            Some(Err(key)) => break key,
            None => break None,
        }
    };
    match (kind.as_deref(), cut.as_deref()) {
        (Some(kind), _) => matches!(kind, "user" | "assistant"),
        (None, Some("attachment")) => false,
        _ => true,
    }
}

/// A value as far as a sniff needs it.
enum Scalar {
    True,
    Text(String),
    Other,
}

/// A JSON object's top-level keys and values, read from a prefix of it.
struct Keys<'t> {
    text: &'t [u8],
    at: usize,
    /// Whether the object's `{` was read.
    started: bool,
}

impl Keys<'_> {
    /// The next key and its value; `Err` with the key whose value the text
    /// ends inside (None when it ends in a key or is no object); None at the
    /// object's end.
    fn next(&mut self) -> Option<Result<(String, Scalar), Option<String>>> {
        self.space();
        let open = if self.started { b',' } else { b'{' };
        if self.started && self.text.get(self.at) == Some(&b'}') {
            return None;
        }
        if self.text.get(self.at) != Some(&open) {
            return Some(Err(None));
        }
        self.at += 1;
        self.started = true;
        self.space();
        let Some(key) = self.string() else { return Some(Err(None)) };
        self.space();
        if self.text.get(self.at) != Some(&b':') {
            return Some(Err(None));
        }
        self.at += 1;
        self.space();
        Some(self.value().ok_or(Some(key.clone())).map(|value| (key, value)))
    }

    fn space(&mut self) {
        while self.text.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }

    /// A string at the cursor, its escapes kept but for `\"`; None when it
    /// is cut.
    fn string(&mut self) -> Option<String> {
        if self.text.get(self.at) != Some(&b'"') {
            return None;
        }
        let mut out = Vec::new();
        let mut i = self.at + 1;
        loop {
            match *self.text.get(i)? {
                b'"' => break,
                b'\\' => {
                    out.push(*self.text.get(i + 1)?);
                    i += 2;
                }
                byte => {
                    out.push(byte);
                    i += 1;
                }
            }
        }
        self.at = i + 1;
        String::from_utf8(out).ok()
    }

    /// The value at the cursor, passed over; None when it is cut.
    fn value(&mut self) -> Option<Scalar> {
        match *self.text.get(self.at)? {
            b'"' => self.string().map(Scalar::Text),
            b'{' | b'[' => self.nested().then_some(Scalar::Other),
            _ => {
                let rest = &self.text[self.at..];
                let len = rest.iter().position(|b| matches!(b, b',' | b'}' | b' ' | b'\n' | b'\t' | b'\r'))?;
                self.at += len;
                Some(if &rest[..len] == b"true" { Scalar::True } else { Scalar::Other })
            }
        }
    }

    /// Pass over the object or array at the cursor: whether it ends.
    fn nested(&mut self) -> bool {
        let mut depth = 0usize;
        while let Some(&byte) = self.text.get(self.at) {
            match byte {
                b'"' => {
                    if self.string().is_none() {
                        return false;
                    }
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        self.at += 1;
                        return true;
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(content: &Value) -> Record {
        Record::parse(json!({"type": "user", "uuid": "u", "message": {"role": "user", "content": content}}).to_string().as_bytes())
            .unwrap()
    }

    #[test]
    fn turn_starts_match_the_lisp_reader() {
        assert!(user(&json!("fix the build")).prompt);
        assert!(user(&json!([{"type": "text", "text": "  look at this"}, {"type": "image"}])).prompt);
        assert!(user(&json!("Delegated task 3 finished")).prompt);
        assert!(user(&json!("<task-notification><status>done</status></task-notification>")).prompt);
        assert!(user(&json!("\n<romacs-message from=\"x\">hi</romacs-message>")).prompt);
        assert!(!user(&json!("<romacs-messages>")).prompt);
        assert!(!user(&json!("<command-name>/clear</command-name>")).prompt);
        assert!(!user(&json!("<local-command-stdout>ok</local-command-stdout>")).prompt);
        assert!(!user(&json!("# AGENTS.md instructions for /x")).prompt);
        assert!(!user(&json!("   ")).prompt);
        assert!(!user(&json!([{"type": "tool_result", "tool_use_id": "t", "content": "out"}])).prompt);
    }

    #[test]
    fn meta_sidechain_and_summaries_begin_no_turn() {
        let line = |extra: Value| {
            let mut object = json!({"type": "user", "uuid": "u", "message": {"content": "hello"}});
            object.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            Record::parse(object.to_string().as_bytes()).unwrap()
        };
        assert!(line(json!({})).prompt);
        assert!(!line(json!({"isMeta": true})).prompt);
        assert!(!line(json!({"isSidechain": true})).prompt);
        let summary = line(json!({"isCompactSummary": true}));
        assert!(!summary.prompt && summary.shown());
    }

    #[test]
    fn calls_results_links_and_checks() {
        let reply = Record::parse(
            json!({"type": "assistant", "uuid": "a", "parentUuid": "p",
                   "message": {"id": "msg_1", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]}})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!((reply.kind, reply.calls.as_slice()), (Kind::Assistant, &["t1".to_owned()][..]));
        assert_eq!((reply.checked_parent(), reply.link()), (Some("p"), Some(("a", false))));
        let result = Record::parse(
            br#"{"type":"user","uuid":"r","parentUuid":"a","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#,
        )
        .unwrap();
        assert_eq!((result.checked_parent(), result.link()), (None, Some(("r", true))));
        let progress = Record::parse(br#"{"type":"progress","uuid":"g","parentUuid":"a"}"#).unwrap();
        assert_eq!((progress.link(), progress.checked_parent(), progress.shown()), (Some(("g", true)), None, false));
        let side = Record::parse(br#"{"type":"user","uuid":"s","parentUuid":"x","isSidechain":true,"message":{"content":"x"}}"#).unwrap();
        assert_eq!((side.link(), side.checked_parent()), (None, None));
        let boundary = Record::parse(
            br#"{"type":"system","subtype":"compact_boundary","uuid":"b","parentUuid":null,"logicalParentUuid":"old"}"#,
        )
        .unwrap();
        assert_eq!((boundary.kind, boundary.checked_parent(), boundary.shown()), (Kind::Boundary, None, false));
        assert_eq!(boundary.link(), Some(("b", false)));
        let orphan = Record::parse(br#"{"type":"assistant","parentUuid":"tip","message":{"content":"x"}}"#).unwrap();
        assert_eq!((orphan.link(), orphan.checked_parent()), (None, Some("tip")));
        assert!(Record::parse(b"not json").is_none());
        assert!(Record::parse(b"[1]").is_none());
    }

    #[test]
    fn a_sniff_reads_what_the_head_tells() {
        let cut = |text: &str| sniff_shown(&text.as_bytes()[..text.len() - 8]);
        assert!(cut(r#"{"parentUuid":"p","isSidechain":false,"promptId":"x","type":"user","message":{"content":"xxxxxxxxxxxx"}}"#));
        assert!(cut(r#"{"parentUuid":"p","isSidechain":false,"message":{"content":[{"type":"text","text":"xxxxxxxxxxxxx"}]}}"#));
        assert!(!cut(r#"{"parentUuid":"p","isSidechain":false,"attachment":{"type":"file","content":"xxxxxxxxxxxx"}}"#));
        assert!(!cut(r#"{"parentUuid":"p","isSidechain":true,"message":{"content":"xxxxxxxxxxxxxxxxxxxxxxx"}}"#));
        assert!(!cut(r#"{"type":"user","isMeta":true,"message":{"content":"xxxxxxxxxxxxxxxxxxxxxxxxxxxx"}}"#));
        assert!(!cut(r#"{"type":"progress","data":{"type":"hook_progress","output":"xxxxxxxxxxxxxxxxx"}}"#));
        assert!(cut(r#"{"type":"assistant","n":1.5,"ok":true,"x":[1,{"a":"}"}],"message":{"content":"xxxxxxxx"}}"#));
        assert!(sniff_shown(b"garbage"));
        assert!(sniff_shown(br#"{"parentUuid":"p","isSid"#));
        assert!(sniff_shown(br#"{"a":"\"}","type":"assistant"}"#));
    }

    #[test]
    fn codex_rollout_parse_and_sniff() {
        let meta = Record::parse_codex(br#"{"type":"session_meta","payload":{"id":"t1"}}"#).unwrap();
        assert!(!meta.shown());
        let prompt = Record::parse_codex(br#"{"type":"event_msg","payload":{"type":"user_message","message":"hello"}}"#).unwrap();
        assert!((prompt.shown(), prompt.prompt) == (true, true));
        let call = Record::parse_codex(br#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c1","arguments":"{}"}}"#).unwrap();
        assert_eq!((call.shown(), call.calls.as_slice()), (true, &["c1".to_owned()][..]));
        let out = Record::parse_codex(br#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}"#).unwrap();
        assert_eq!((out.shown(), out.results.as_slice()), (true, &["c1".to_owned()][..]));
        assert!(!Record::parse_codex(br#"{"type":"response_item","payload":{"type":"message","role":"user","content":"hello"}}"#).unwrap().shown());
        assert!(!sniff_shown_codex(br#"{"timestamp":"t","type":"session_meta","payload":{"#));
        assert!(sniff_shown_codex(br#"{"timestamp":"t","type":"response_item","payload":{"#));
    }
}
