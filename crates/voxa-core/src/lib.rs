//! Shared, platform-independent contracts for Voxa.

/// One mono 16 kHz PCM chunk passed between capture, import and transcription.
pub struct Frame {
    pub data: [i16; 640],
    /// Valid sample count in `data`; always <= `data.len()`.
    pub len: usize,
}
