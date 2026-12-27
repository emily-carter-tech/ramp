//! Track list (`track-list` property) parsing.

use std::os::raw::c_char;

use libmpv_sys::{
    mpv_format_MPV_FORMAT_FLAG, mpv_format_MPV_FORMAT_INT64, mpv_format_MPV_FORMAT_NODE_MAP,
    mpv_format_MPV_FORMAT_STRING, mpv_node,
};

use crate::utils::cstr_to_string;

/// Kind of a track, as reported by the `type` key of a `track-list` entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrackType {
    Video,
    Audio,
    Subtitle,
    #[default]
    Unknown,
}

impl TrackType {
    /// Map the raw `type` string of a `track-list` entry.
    fn from_mpv(s: &str) -> Self {
        match s {
            "video" => Self::Video,
            "audio" => Self::Audio,
            "sub" | "subtitle" => Self::Subtitle,
            _ => Self::Unknown,
        }
    }
}

/// One entry of mpv's `track-list` property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub id: i64,
    pub track_type: TrackType,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub selected: bool,
    pub default: bool,
}

/// Parse a `track-list` node (an array of maps) into [`Track`]s.
///
/// Unexpected shapes yield an empty vector rather than a panic; individual
/// entries without an `id` are skipped.
pub fn parse_track_list(node: &mpv_node) -> Vec<Track> {
    let Some((num, values)) = list_parts(node) else {
        return Vec::new();
    };
    if node.format != libmpv_sys::mpv_format_MPV_FORMAT_NODE_ARRAY || num < 0 {
        return Vec::new();
    }
    (0..num as usize)
        .filter_map(|i| {
            // SAFETY: `values` points to `num` entries owned by mpv, which
            // outlive `node` and therefore this borrow.
            Some(parse_track(unsafe { &*values.add(i) }))
        })
        .flatten()
        .collect()
}

/// Convert one `track-list` entry (a `MPV_FORMAT_NODE_MAP`) into a [`Track`].
fn parse_track(entry: &mpv_node) -> Option<Track> {
    let (num, values, keys) = map_parts(entry)?;
    let mut id = None;
    let mut track_type = TrackType::Unknown;
    let mut title = None;
    let mut lang = None;
    let mut codec = None;
    let mut selected = false;
    let mut default = false;
    for i in 0..num.max(0) as usize {
        // SAFETY: `keys` and `values` point to `num` entries owned by mpv,
        // valid while the node tree is alive.
        let (key, value) = unsafe { (key_at(keys, i), &*values.add(i)) };
        match key.as_deref() {
            Some("id") => id = node_int(value),
            Some("type") => track_type = node_string(value).map(|s| TrackType::from_mpv(&s)).unwrap_or_default(),
            Some("title") => title = node_string(value),
            Some("lang") => lang = node_string(value),
            Some("codec") => codec = node_string(value),
            Some("selected") => selected = node_flag(value).unwrap_or(false),
            Some("default") => default = node_flag(value).unwrap_or(false),
            _ => {}
        }
    }
    Some(Track {
        id: id?,
        track_type,
        title,
        lang,
        codec,
        selected,
        default,
    })
}

/// Return `(num, values)` if `node` is a node array or map with a list.
fn list_parts(node: &mpv_node) -> Option<(i32, *mut mpv_node)> {
    if !matches!(
        node.format,
        libmpv_sys::mpv_format_MPV_FORMAT_NODE_ARRAY | mpv_format_MPV_FORMAT_NODE_MAP
    ) {
        return None;
    }
    // SAFETY: reading a union field is sound because the format check above
    // selects the `list` variant; mpv always initializes the full node.
    let list = unsafe { node.u.list };
    if list.is_null() {
        return None;
    }
    // SAFETY: format is a list format and `list` is non-null, so it points
    // to a valid `mpv_node_list` owned by mpv.
    let list = unsafe { &*list };
    Some((list.num, list.values))
}

/// Return `(num, values, keys)` if `node` is a `MPV_FORMAT_NODE_MAP`.
fn map_parts(node: &mpv_node) -> Option<(i32, *mut mpv_node, *mut *mut c_char)> {
    if node.format != mpv_format_MPV_FORMAT_NODE_MAP {
        return None;
    }
    // SAFETY: reading a union field is sound because the format check above
    // selects the `list` variant; mpv always initializes the full node.
    let list = unsafe { node.u.list };
    if list.is_null() {
        return None;
    }
    // SAFETY: see `list_parts`.
    let list = unsafe { &*list };
    Some((list.num, list.values, list.keys))
}

/// # Safety
/// `keys` must point to at least `i + 1` valid entries.
unsafe fn key_at(keys: *mut *mut c_char, i: usize) -> Option<String> {
    // SAFETY: caller guarantees the index is in bounds; the key string is
    // owned by mpv and NUL-terminated.
    let key = unsafe { *keys.add(i) };
    // SAFETY: `cstr_to_string` accepts null or a valid C string.
    unsafe { cstr_to_string(key) }
}

/// Read a `MPV_FORMAT_STRING` node.
fn node_string(node: &mpv_node) -> Option<String> {
    if node.format != mpv_format_MPV_FORMAT_STRING {
        return None;
    }
    // SAFETY: format is STRING, so `u.string` is null or a valid
    // NUL-terminated string owned by mpv.
    unsafe { cstr_to_string(node.u.string) }
}

/// Read a `MPV_FORMAT_INT64` node.
fn node_int(node: &mpv_node) -> Option<i64> {
    (node.format == mpv_format_MPV_FORMAT_INT64)
        // SAFETY: format is INT64, so the `int64` variant is active.
        .then_some(unsafe { node.u.int64 })
}

/// Read a `MPV_FORMAT_FLAG` node.
fn node_flag(node: &mpv_node) -> Option<bool> {
    (node.format == mpv_format_MPV_FORMAT_FLAG)
        // SAFETY: format is FLAG, so the `flag` variant is active.
        .then_some(unsafe { node.u.flag != 0 })
}

