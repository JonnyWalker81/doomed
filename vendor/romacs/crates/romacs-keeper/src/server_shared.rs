// What sessions share with the keeper on every system: included by
// server.rs (Linux) and server_off.rs.

/// What differs between keeper builds, so tests can stand in for the next.
#[derive(Clone, Copy)]
pub struct Build {
    /// The newest table this build reads; it writes that version.
    pub table: u16,
}

impl Default for Build {
    fn default() -> Self { Self { table: TABLE_VERSION } }
}

/// The identity of an executable whose BYTES the caller read: a hash of them.
#[must_use]
pub fn bytes_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3))
}
