//! Sort object keys and copy validated JSON without building its values.

use std::ops::Range;

use crate::scanner::{Error, ErrorKind, Event, EventKind, NumberKind, Scanner, Surrogates};
use crate::strings::{Rewrite, rewrite};

/// serde_json reads 127 nested containers, and a host's record is one more
/// around the payload: what is copied can be read back.
const MAX_CONTAINERS: usize = 126;

/// Copy one JSON value with compact separators and keys sorted by decoded
/// UTF-8 bytes. The last member of a duplicate key supplies its spelling
/// and value. Scalar spellings are kept except for lone surrogate escapes.
///
/// Refuse more than 126 nested containers, numbers beyond finite f64 range
/// and malformed JSON. The caller can keep an entire refused line as a
/// JSON string.
pub fn copy(input: &[u8]) -> Result<Vec<u8>, Error> {
    let tape = Tape::read(input)?;
    let mut output = Vec::with_capacity(input.len());
    tape.write_value(0, &mut output);
    Ok(output)
}

/// The host can keep borrowing its input throughout the scan.
struct Reader<'a> {
    input: &'a [u8],
    scan: Scanner,
}

impl Reader<'_> {
    fn next(&mut self) -> Result<Option<Event>, Error> {
        self.scan.next(self.input)
    }
}

/// Raw spans, and the index after each value's subtree. Container end events
/// close the subtree and occupy no slot of their own.
struct Node {
    event: Event,
    next: usize,
}

struct Tape<'a> {
    input: &'a [u8],
    nodes: Vec<Node>,
}

impl<'a> Tape<'a> {
    fn read(input: &'a [u8]) -> Result<Self, Error> {
        let mut reader = Reader {
            input,
            scan: Scanner::with_surrogates(MAX_CONTAINERS, Surrogates::Repair),
        };
        let mut tape = Self {
            input,
            nodes: Vec::with_capacity(32),
        };
        let mut open = [0; MAX_CONTAINERS];
        let mut depth = 0;
        while let Some(event) = reader.next()? {
            let index = tape.nodes.len();
            match event.kind {
                EventKind::ObjectStart | EventKind::ArrayStart => {
                    let Some(slot) = open.get_mut(depth) else {
                        return Err(Error {
                            kind: ErrorKind::Depth,
                            position: event.end,
                        });
                    };
                    *slot = index;
                    depth += 1;
                }
                EventKind::ObjectEnd | EventKind::ArrayEnd => {
                    depth -= 1;
                    tape.nodes[open[depth]].next = index;
                    continue;
                }
                EventKind::Number(kind) => {
                    check_number(&input[event.start..event.end], kind, event.end)?
                }
                _ => {}
            }
            tape.nodes.push(Node {
                event,
                next: index + 1,
            });
        }
        reader.scan.finish(input)?;
        Ok(tape)
    }

    fn raw(&self, entry: usize) -> &'a [u8] {
        let event = self.nodes[entry].event;
        &self.input[event.start..event.end]
    }

    fn write_value(&self, entry: usize, output: &mut Vec<u8>) {
        match self.nodes[entry].event.kind {
            EventKind::ObjectStart => self.write_object(entry, output),
            EventKind::ArrayStart => self.write_array(entry, output),
            EventKind::Key(_) | EventKind::String(_) => self.write_string(entry, output),
            _ => output.extend_from_slice(self.raw(entry)),
        }
    }

    fn write_array(&self, entry: usize, output: &mut Vec<u8>) {
        output.push(b'[');
        let mut child = entry + 1;
        while child < self.nodes[entry].next {
            if child != entry + 1 {
                output.push(b',');
            }
            self.write_value(child, output);
            child = self.nodes[child].next;
        }
        output.push(b']');
    }

    fn object_members(&self, entry: usize) -> (Vec<Member>, Vec<u8>) {
        let mut members = Vec::new();
        let mut decoded = Vec::new();
        let mut child = entry + 1;
        while child < self.nodes[entry].next {
            let EventKind::Key(flags) = self.nodes[child].event.kind else {
                unreachable!("an object member starts with a key")
            };
            let key = flags.escaped.then(|| {
                let raw = self.raw(child);
                let start = decoded.len();
                rewrite_sound(&raw[1..raw.len() - 1], &mut decoded, Rewrite::All);
                start..decoded.len()
            });
            members.push(Member {
                entry: child,
                decoded: key,
            });
            child = self.nodes[child + 1].next;
        }
        (members, decoded)
    }

    fn key_bytes<'b>(&'b self, member: &Member, decoded: &'b [u8]) -> &'b [u8] {
        if let Some(range) = &member.decoded {
            &decoded[range.clone()]
        } else {
            let raw = self.raw(member.entry);
            &raw[1..raw.len() - 1]
        }
    }

    fn write_object(&self, entry: usize, output: &mut Vec<u8>) {
        let (mut members, decoded) = self.object_members(entry);
        let key = |member: &Member| self.key_bytes(member, &decoded);
        // For equivalent keys, sort the last member first so dedup keeps it.
        members.sort_unstable_by(|a, b| key(a).cmp(key(b)).then_with(|| b.entry.cmp(&a.entry)));
        members.dedup_by(|a, b| key(a) == key(b));

        output.push(b'{');
        for (index, member) in members.into_iter().enumerate() {
            if index != 0 {
                output.push(b',');
            }
            self.write_string(member.entry, output);
            output.push(b':');
            self.write_value(member.entry + 1, output);
        }
        output.push(b'}');
    }

    fn write_string(&self, entry: usize, output: &mut Vec<u8>) {
        let flags = match self.nodes[entry].event.kind {
            EventKind::Key(flags) | EventKind::String(flags) => flags,
            _ => unreachable!("quoted string"),
        };
        if flags.repair {
            rewrite_sound(self.raw(entry), output, Rewrite::Repaired);
        } else {
            output.extend_from_slice(self.raw(entry));
        }
    }
}

/// Keys need their decoded bytes for comparison, while output keeps every
/// sound escape as it was.
fn rewrite_sound(input: &[u8], output: &mut Vec<u8>, which: Rewrite) {
    if rewrite(input, output, Surrogates::Repair, which).is_err() {
        unreachable!("the scanner validated this escape");
    }
}

struct Member {
    entry: usize,
    decoded: Option<Range<usize>>,
}

fn check_number(bytes: &[u8], kind: NumberKind, position: usize) -> Result<(), Error> {
    // Every integer with at most 308 digits fits the finite f64 range.
    if kind == NumberKind::Integer && bytes.len() <= 308 {
        return Ok(());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Error {
        kind: ErrorKind::Utf8,
        position,
    })?;
    if text.parse::<f64>().is_ok_and(f64::is_finite) {
        Ok(())
    } else {
        Err(Error {
            kind: ErrorKind::NumberRange,
            position,
        })
    }
}
