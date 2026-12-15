// Adapted from anomalyco/hex v3.8.1, src/dictation/cleanup/v2/decode.rs. See licenses/Hex-MIT.txt.
/// What happens to a word.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Keep,
    DeleteFiller,
    DeleteOpener,
    DeleteRestart,
    DeleteCorrection,
}

impl Action {
    pub(crate) fn is_delete(self) -> bool {
        self != Self::Keep
    }
}
