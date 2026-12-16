//! A byte prefix retained under a per-stream cap.
//!
//! Streams still have to be drained to EOF — leaving a writer blocked on a full
//! pipe is worse than losing output — so the cap applies to what is kept, not
//! what is read.

/// The retained prefix and the total that passed through. Once the cap is hit
/// the prefix is final: trimming an incomplete character frees a byte or two,
/// and refilling them would splice later bytes onto a prefix that no longer ends
/// where the cap did.
#[derive(Default)]
pub(crate) struct CappedPrefix {
    bytes: Vec<u8>,
    total: usize,
    capped: bool,
}

impl CappedPrefix {
    pub(crate) fn push(&mut self, chunk: &[u8], cap: usize) {
        self.total = self.total.saturating_add(chunk.len());
        if self.capped {
            return;
        }
        let room = cap.saturating_sub(self.bytes.len());
        if chunk.len() < room {
            self.bytes.extend_from_slice(chunk);
            return;
        }
        self.bytes.extend_from_slice(&chunk[..room]);
        truncate_incomplete_utf8(&mut self.bytes);
        self.capped = true;
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }

    pub(crate) fn total(&self) -> usize {
        self.total
    }

    /// Bytes read but not retained.
    pub(crate) fn omitted(&self) -> usize {
        self.total.saturating_sub(self.bytes.len())
    }
}

/// Cut a byte buffer whose end fell inside a multi-byte UTF-8 character.
/// A sequence is at most four bytes, so only the last three can hide a lead.
pub(crate) fn truncate_incomplete_utf8(bytes: &mut Vec<u8>) {
    let len = bytes.len();
    let start = len.saturating_sub(3);
    let Some(lead) = (start..len)
        .rev()
        .find(|&index| bytes[index] & 0xC0 != 0x80)
    else {
        return;
    };
    let width = match bytes[lead] {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    };
    if len - lead < width {
        bytes.truncate(lead);
    }
}
