//! Playback events surfaced by [`crate::engine::Engine::poll_events`].

/// A libmpv event translated into a Rust-friendly value.
///
/// Events that carry no data the UI cares about are collapsed into unit
/// variants; anything unmapped is reported as [`Event::Unknown`] with its raw
/// `mpv_event_id` so callers can log it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Playback of the current file ended; carries the `mpv_end_file_reason`
    /// from `mpv_event_end_file.reason` (0 = EOF, 2 = stopped by a new
    /// loadfile/playlist command, 3 = quit, 4 = error, 5 = redirect).
    EndFile(i64),
    /// A file has been loaded and decoding can begin.
    FileLoaded,
    /// The player has entered idle mode after the playlist was exhausted.
    IdleActive,
    /// Periodic state update (happens on seeks, pause toggles, …).
    Tick,
    /// An event id this crate does not map.
    Unknown(u32),
}

/// Map a raw libmpv event id to an [`Event`].
///
/// `reason` is the `mpv_event_end_file.reason` field and is only meaningful
/// for `MPV_EVENT_END_FILE`.
pub(crate) fn from_event_id(id: u32, reason: i64) -> Event {
    use libmpv_sys::{
        mpv_event_id_MPV_EVENT_END_FILE, mpv_event_id_MPV_EVENT_FILE_LOADED,
        mpv_event_id_MPV_EVENT_IDLE, mpv_event_id_MPV_EVENT_TICK,
    };

    match id {
        mpv_event_id_MPV_EVENT_END_FILE => Event::EndFile(reason),
        mpv_event_id_MPV_EVENT_FILE_LOADED => Event::FileLoaded,
        // Upstream renamed MPV_EVENT_IDLE to MPV_EVENT_IDLE_ACTIVE in client
        // API 1.105 without changing its value; the bindings still use the
        // old name.
        mpv_event_id_MPV_EVENT_IDLE => Event::IdleActive,
        mpv_event_id_MPV_EVENT_TICK => Event::Tick,
        other => Event::Unknown(other),
    }
}
