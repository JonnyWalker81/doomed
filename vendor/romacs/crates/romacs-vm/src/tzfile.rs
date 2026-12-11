//! TZif zone files as glibc's tzfile.c uses them: the transition table,
//! and the POSIX footer for times after it.
use crate::posix_tz::{Local, PosixTz};

#[derive(Clone, Copy, Debug)]
struct Type { offset: i64, dst: bool, name: usize }

#[derive(Clone, Debug)]
pub(crate) struct TzFile {
    transitions: Vec<i64>,
    indices: Vec<usize>,
    types: Vec<Type>,
    names: Vec<u8>,
    footer: Option<PosixTz>,
}

fn be(bytes: &[u8], at: usize, width: usize) -> Option<i64> {
    let b = bytes.get(at..at + width)?;
    Some(if width == 8 { i64::from_be_bytes(b.try_into().ok()?) } else { i64::from(i32::from_be_bytes(b.try_into().ok()?)) })
}

impl TzFile {
    /// The version 2+ body when present, else version 1. None for a file
    /// this reader does not take: not TZif, truncated, or with leap seconds
    /// (whose timescale it would misread).
    pub(crate) fn parse(bytes: &[u8]) -> Option<TzFile> {
        // isutcnt isstdcnt leapcnt timecnt typecnt charcnt
        let counts = |at: usize| -> Option<[usize; 6]> {
            if bytes.get(at..at + 4)? != b"TZif" { return None; }
            let mut out = [0; 6];
            for (i, n) in out.iter_mut().enumerate() { *n = be(bytes, at + 20 + i * 4, 4)? as u32 as usize; }
            Some(out)
        };
        let size = |c: [usize; 6], width: usize| -> Option<usize> {
            c[3].checked_mul(width + 1)?.checked_add(c[4].checked_mul(6)?)?.checked_add(c[5])?
                .checked_add(c[2].checked_mul(width + 4)?)?.checked_add(c[1])?.checked_add(c[0])
        };
        let first = counts(0)?;
        let (start, width, c) = if matches!(bytes.get(4), Some(b'2' | b'3' | b'4')) {
            let second = 44usize.checked_add(size(first, 4)?)?;
            (second + 44, 8, counts(second)?)
        } else {
            (44, 4, first)
        };
        let [_, _, leaps, times, types, chars] = c;
        if leaps != 0 || types == 0 { return None; }
        let end = start.checked_add(size(c, width)?)?;
        bytes.get(..end)?;
        let transitions = (0..times).map(|i| be(bytes, start + i * width, width)).collect::<Option<Vec<_>>>()?;
        let indices: Vec<usize> = bytes[start + times * width..start + times * (width + 1)].iter().map(|&b| usize::from(b)).collect();
        if indices.iter().any(|&i| i >= types) { return None; }
        let info = start + times * (width + 1);
        let names = bytes[info + types * 6..info + types * 6 + chars].to_vec();
        let types = (0..types).map(|i| Type {
            offset: be(bytes, info + i * 6, 4).unwrap(),
            dst: bytes[info + i * 6 + 4] != 0,
            name: usize::from(bytes[info + i * 6 + 5]),
        }).collect();
        let footer = (width == 8).then(|| std::str::from_utf8(&bytes[end..]).ok().map(|s| s.trim_matches('\n').to_string())).flatten()
            .filter(|s| !s.is_empty()).map(|s| PosixTz::parse(&s));
        Some(TzFile { transitions, indices, types, names, footer })
    }

    fn local(&self, t: &Type) -> Option<Local> {
        let tail = self.names.get(t.name..)?;
        let name = &tail[..tail.iter().position(|&b| b == 0)?];
        Some(Local { name: String::from_utf8_lossy(name).into_owned(), offset: t.offset, dst: t.dst })
    }

    /// __tzfile_compute: the zone at UTC time T. Before the first transition
    /// it is the first standard type; from the last one on, the footer rule.
    pub(crate) fn at(&self, t: i64) -> Option<Local> {
        if self.transitions.is_empty() || t < self.transitions[0] {
            let first = self.types.iter().find(|ty| !ty.dst).unwrap_or(&self.types[0]);
            return self.local(first);
        }
        if t >= *self.transitions.last().unwrap() && let Some(footer) = &self.footer {
            return Some(footer.at(t));
        }
        let i = self.transitions.partition_point(|&x| x <= t) - 1;
        self.local(&self.types[self.indices[i]])
    }
}
