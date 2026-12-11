//! fns.c's `buffer-line-statistics`: one pass over a buffer's text, chunk
//! by chunk, counting its lines and their lengths in bytes.
use super::{Fault, Leaf, Value};

/// Lines seen so far: their count, the longest, the running mean of their
/// lengths, and the length of the line still open at the last chunk's end.
#[derive(Default)]
struct LineStats { lines: usize, longest: usize, mean: f64, open: usize }

impl LineStats {
    /// The lines CHUNK ends, and the start of the one it leaves open.
    fn feed(&mut self, chunk: &[u8]) {
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', chunk) {
            self.close(self.open + (end - start));
            self.open = 0;
            start = end + 1;
        }
        self.open += chunk.len() - start;
    }
    /// Count a line of LENGTH bytes, its mean as GNU updates it (Knuth's
    /// recurrence), so floats agree to the last digit.
    #[expect(clippy::cast_precision_loss, reason = "GNU's mean is a double over the same counts")]
    fn close(&mut self, length: usize) {
        self.longest = self.longest.max(length);
        self.lines += 1;
        self.mean += (length as f64 - self.mean) / self.lines as f64;
    }
    /// The statistics, a last line without a newline counted.
    fn finish(mut self) -> (usize, usize, f64) {
        if self.open > 0 { self.close(self.open); }
        (self.lines, self.longest, self.mean)
    }
}

// The whole text, narrowing aside, as GNU's scan of the buffer and its gap.
// After a line its gap splits, GNU's scan skips as many bytes after the
// gap as the line held before it, so its answer depends on where the gap
// is; this one counts every line as the text holds it.
defsubr! { name = "buffer-line-statistics", gnu = "fns.c:6492", effect = Reads,
fn buffer_line_statistics(cx; optional buffer_or_name: Value) {
    let buffer = if buffer_or_name == Value::NIL { cx.current_buffer()? } else { cx.lifecycle_get(buffer_or_name)? };
    if buffer == Value::NIL {
        // nsberror (buffer.c:408)
        return Err(Fault::Error(format!("No buffer named {}", cx.string_text(buffer_or_name)?)));
    }
    let (lines, longest, mean) = if cx.lifecycle_live_p(buffer) { statistics(cx, buffer)? } else { (0, 0, 0.0) };
    let count = |n: usize| i64::try_from(n).map_err(|e| Fault::Error(e.to_string())).and_then(|n| Value::integer(n).map_err(Fault::Error));
    let items = [count(lines)?, count(longest)?, cx.float(mean)];
    Ok(items.into_iter().rev().fold(Value::NIL, |tail, item| cx.cons(item, tail)))
}}

/// BUFFER's line statistics. Inside the quit scope, a C-g between chunks
/// stops the scan and the poll quits; a poll that does not quit (what
/// stopped it is taken) scans again with no probe.
fn statistics(cx: &mut Leaf<'_>, buffer: Value) -> std::result::Result<(usize, usize, f64), Fault> {
    cx.quittable(|cx| {
        let stop = cx.native_stop();
        if let Some(found) = scan(cx, buffer, &|| stop.due())? { return Ok(found); }
        cx.native_poll()?;
        Ok(scan(cx, buffer, &|| false)?.unwrap_or_default())
    })
}

/// BUFFER's statistics, or None when PROBE stopped the scan between chunks.
fn scan(cx: &Leaf<'_>, buffer: Value, probe: &dyn Fn() -> bool) -> std::result::Result<Option<(usize, usize, f64)>, Fault> {
    let mut stats = LineStats::default();
    let done = cx.for_each_buffer_chunk(buffer, |chunk| { stats.feed(chunk); !probe() })?;
    Ok(done.then(|| stats.finish()))
}

#[cfg(test)]
mod tests {
    use super::LineStats;

    fn stats(chunks: &[&[u8]]) -> (usize, usize, f64) {
        let mut stats = LineStats::default();
        for chunk in chunks { stats.feed(chunk); }
        stats.finish()
    }

    #[test]
    fn lines_are_counted_across_chunks() {
        assert_eq!(stats(&[]), (0, 0, 0.0));
        assert_eq!(stats(&[b"ab\ncdef\n\nxyz"]), (4, 4, 2.25));
        assert_eq!(stats(&[b"ab\ncd", b"ef\n", b"\nx", b"yz"]), (4, 4, 2.25));
        assert_eq!(stats(&[b"abcdefgh\nij\nklmnopqrstu\nvw"]), stats(&[b"abcde", b"fgh\nij\nklmnopqrstu\nvw"]));
        assert_eq!(stats(&[b"a\n"]), (1, 1, 1.0));
        assert_eq!(stats(&[b"\n\n"]), (2, 0, 0.0));
    }
}
