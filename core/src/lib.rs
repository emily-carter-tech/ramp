//! # ramp-core
//!
//! Media engine for the Rust Android Media Player. Wraps the libmpv client
//! API behind a small, thread-safe facade that is friendly to JNI.

pub mod engine;
pub mod error;
pub mod events;
pub mod property;
pub mod track;
pub mod utils;

pub use engine::Engine;
pub use error::{Error, Result};
pub use events::Event;
pub use property::{Property, PropertyMap};
pub use track::{Track, TrackType};
pub use utils::cstr;
