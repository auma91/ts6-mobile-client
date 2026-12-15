use super::{Clock, Cursor, Error, Owner, Session, Transport};
use ts6_audio::{CaptureSender, CaptureSource, PcmFrame, PlaybackCallback, PlaybackWriter};

impl<T: Transport, C: Clock> Session<T, CaptureSource, C> {
    /// Send at most one fresh frame at the synchronous transport boundary.
    /// Call from the Rust session worker with the capture clock. The closure
    /// runs serialized with mute and close and must neither block nor reenter
    /// this session. Never defer a send or forward PCM to managed callbacks.
    pub fn transmit_next<R>(
        &self,
        sender: &mut CaptureSender,
        now_ms: u64,
        send: impl FnOnce(&PcmFrame, u64) -> R,
    ) -> Option<R> {
        let state = self.lock();
        let Owner::Open(control) = &state.owner else {
            return None;
        };
        sender.transmit_next(control, now_ms, send)
    }

    /// Register a fresh Rust playout worker and device endpoint for this room.
    /// Bind the writer to the original receive stream. Discard the decoder,
    /// mixer and queued input when replacing it. Quiesce the old device before
    /// releasing callbacks. Already submitted hardware buffers are host-owned.
    pub fn start_playback(
        &self,
        cursor: Cursor,
    ) -> Result<(PlaybackWriter, PlaybackCallback), Error> {
        let mut state = self.lock();
        let Owner::Open(control) = &mut state.owner else {
            return Err(Error::Closed);
        };
        control.start_playback(cursor)
    }
}
